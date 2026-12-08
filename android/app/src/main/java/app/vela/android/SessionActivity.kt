package app.vela.android

import android.Manifest
import android.content.BroadcastReceiver
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Outline
import android.media.AudioManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.util.Base64
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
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
import app.vela.android.session.SessionBackGuard
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.Lifecycle
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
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
import androidx.compose.ui.draw.blur
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsAnimationCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.lifecycleScope
import app.vela.android.audio.VelaAudioPlayer
import app.vela.android.clipboard.VelaClipboardBridge
import app.vela.android.input.AppAwareShortcutPresets
import app.vela.android.input.CoalescedInputEvent
import app.vela.android.input.HardwareInputMapper
import app.vela.android.input.StylusTiltConverter
import app.vela.android.input.TouchpadGestureEngine
import app.vela.android.input.VelaImeProxyView
import app.vela.android.input.VelaShortcut
import app.vela.android.input.VelaShortcutCodec
import app.vela.android.input.VelaShortcutPrefs
import app.vela.android.input.VsyncInputDispatcher
import app.vela.android.prefs.DeviceFormFactor
import app.vela.android.prefs.TargetDisplaySpec
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.prefs.VelaDisplayProfile
import app.vela.android.prefs.VelaHardwareCapabilities
import app.vela.android.prefs.VelaHostStore
import app.vela.android.security.VelaCredentialVault
import app.vela.android.service.VelaSessionService
import app.vela.android.session.LockScreenDecision
import app.vela.android.session.WindowsLockUnlockPolicy
import app.vela.android.transport.ConnectionPathClassifier
import app.vela.android.transport.ReconnectBackoff
import app.vela.android.transport.VelaFileTransferUtils
import app.vela.android.transport.VelaNativeCallback
import app.vela.android.transport.VelaNativeClient
import app.vela.android.transport.VelaRfbCallback
import app.vela.android.transport.VelaRfbClient
import app.vela.android.ui.CapsuleAppSwitcherButton
import app.vela.android.ui.EmptyVirtualDesktopPrompt
import app.vela.android.ui.VelaAppSwitcherSheetContent
import app.vela.android.ui.VelaColors
import app.vela.android.ui.VelaHaptics
import app.vela.android.ui.VelaIcons
import app.vela.android.ui.VelaLockUnlockOverlay
import app.vela.android.ui.VelaShortcutEditorSheetContent
import app.vela.android.ui.VelaTheme
import app.vela.android.ui.applyVelaImmersiveFullscreen
import app.vela.android.video.FrameSurfacePresenter
import app.vela.android.video.RemoteCursorOverlayView
import app.vela.android.video.VideoDecodeRouteState
import app.vela.android.video.VideoViewportRect
import app.vela.android.video.applySurfaceFrameRate
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs

data class MacWindowItem(
    val windowId: Int,
    val appName: String,
    val bundleId: String,
    val title: String,
    val displayIndex: Int,
    val onVirtual: Boolean
)

class SessionActivity : FragmentActivity(), VelaNativeCallback {
    companion object {
        internal const val GEOMETRY_RESIZE_DEBOUNCE_MS = 250L
        internal const val UNLOCK_RETRY_WATCHDOG_MS = 5500L
        internal const val MAC_AUTO_BIOMETRIC_DELAY_MS = 180L
        internal const val WINDOWS_AUTO_BIOMETRIC_DELAY_MS = 220L
        internal const val WINDOWS_UNLOCK_FALLBACK_RETURN_DELAY_MS = 180L
        internal const val MAX_INCOMING_FILE_BYTES: Long = 512L * 1024L * 1024L

        /**
         * Serial teardown coordinator preventing unawaited `onDestroy()` socket/handle teardown
         * from racing with a subsequent `SessionActivity` connection on rapid exit + relaunch.
         */
        private val sessionTeardownExecutor = Executors.newSingleThreadExecutor { runnable ->
            Thread(runnable, "vela-session-teardown").apply { isDaemon = true }
        }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private val client = VelaNativeClient()
    private val rfbClient = VelaRfbClient()
    private var presenter: FrameSurfacePresenter? = null
    private var audioPlayer: VelaAudioPlayer? = null
    private var clipboardBridge: VelaClipboardBridge? = null
    private var gestureEngine: TouchpadGestureEngine? = null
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
    private val videoDecodeRoute = VideoDecodeRouteState<Surface>()
    private var remoteVideoWidth: Int = 0
    private var remoteVideoHeight: Int = 0
    @Volatile
    private var currentViewportRect: VideoViewportRect = VideoViewportRect(0, 0, 0, 0)
    @Volatile
    private var lastFocusYNorm: Float = 0.5f
    @Volatile
    private var currentImeBottomPx: Int = 0
    @Volatile
    private var currentViewportShiftY: Float = 0f

    private var statusText by mutableStateOf("正在连接…")
    private var lastError by mutableStateOf("")
    private var connectedAddr by mutableStateOf("")
    private var isConnected by mutableStateOf(false)
    private var hasFirstFrame by mutableStateOf(false)
    private var isReconnecting by mutableStateOf(false)
    private var reconnectExhausted by mutableStateOf(false)
    private var liveFps by mutableIntStateOf(0)
    private var liveStillActive by mutableStateOf(false)
    private var transientToast by mutableStateOf<String?>(null)
    private var toastHideRunnable: Runnable? = null
    private var ambientBadgeText by mutableStateOf<String?>(null)
    private var ambientBadgeHideRunnable: Runnable? = null
    private var launchPreviewBitmap by mutableStateOf<ImageBitmap?>(null)
    private var imeVisibleState by mutableStateOf(false)

    private val reconnectBackoff = ReconnectBackoff(
        jitterFraction = ReconnectBackoff.DEFAULT_JITTER_FRACTION
    )
    private val ndkTelemetryActive = AtomicBoolean(false)
    private var ndkTelemetryPollJob: Job? = null
    private var lastNdkDecodedFrames: Long = 0L
    private var lastNdkGopId: Int = 0
    private var lastNdkFrameId: Int = 0

    // Low-latency Wi-Fi lock, ConnectivityManager roaming callback & thermal throttling
    private var wifiLowLatencyLock: WifiManager.WifiLock? = null
    private var connectivityManager: ConnectivityManager? = null
    private var networkCallbackRegistered = false
    @Volatile
    private var activeNetworkHandle: Long = -1L
    @Volatile
    private var activeTransportIsWifi: Boolean? = null
    private var powerManager: PowerManager? = null
    private var thermalListenerRegistered = false
    @Volatile
    private var thermalThrottled = false
    private var swapCtrlAndCmd by mutableStateOf(VelaAppPrefs.DEFAULT_SWAP_CTRL_CMD)
    private var sessionAutoAcceptFiles by mutableStateOf(false)

    private data class PendingIncomingFileOffer(
        val transferId: Long,
        val filename: String,
        val sizeBytes: Long
    )
    private var pendingIncomingFileOffer by mutableStateOf<PendingIncomingFileOffer?>(null)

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
    private var hasConnectedOnce = false
    private var reconnectRunnable: Runnable? = null
    private var connectGeneration = 0
    private var connectCandidates: List<String> = emptyList()
    private var rfbCandidates: List<String> = emptyList()
    private var connectPinnedFp: String = ""
    private var connectP2pEndpointId: String = ""
    private var connectLanIp: String = ""
    private var connectRemoteIp: String = ""
    private var connectPort: Int = 47890
    private var connectHostId: String = ""
    private var connectHostName: String = "My Computer"
    private var disconnectReceiverRegistered = false

    private val disconnectReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == VelaSessionService.ACTION_DISCONNECT_REQUEST) {
                markIntentionalDisconnect()
                finish()
            }
        }
    }

    private var composingPreview by mutableStateOf("")
    private var dockExpanded by mutableStateOf(true)
    private var showShortcutStrip by mutableStateOf(false)
    private var directTouchMode by mutableStateOf(false)
    private var orientationLocked by mutableStateOf(false)
    private var isPortrait by mutableStateOf(true)
    private var preferredRefreshHz by mutableIntStateOf(VelaAppPrefs.DEFAULT_PREFERRED_REFRESH_HZ)
    private var displayPlacement by mutableStateOf(VelaAppPrefs.DEFAULT_PHONE_DISPLAY_PLACEMENT)
    private var clientCursorEnabled by mutableStateOf(VelaAppPrefs.DEFAULT_CLIENT_CURSOR_ENABLED)
    private var videoColorMode by mutableStateOf(VelaAppPrefs.DEFAULT_VIDEO_COLOR_MODE)

    // Focus-Borrow confirmation notice (shown when Mac physical HID is active <1.5s)
    private var focusNotice by mutableStateOf<Triple<String, Float, Float>?>(null)

    // Bottom sheets: Window Pull/Return, More/Telemetry, Custom Shortcuts, and AX Semantic Reader
    private var showWindowsSheet by mutableStateOf(false)
    private var showMoreSheet by mutableStateOf(false)
    private var showShortcutEditorSheet by mutableStateOf(false)
    private var windowsList by mutableStateOf<List<MacWindowItem>>(emptyList())
    private var appIcons by mutableStateOf<Map<String, ImageBitmap>>(emptyMap())
    private var windowThumbnails by mutableStateOf<Map<Int, ImageBitmap>>(emptyMap())
    private var activeAppBundleId by mutableStateOf("")
    private var activeAppName by mutableStateOf("")
    private var activeAppIsTerminal by mutableStateOf(false)
    private var hostOs by mutableStateOf("macos")
    private var hostAudioSupported by mutableStateOf(false)
    private var hostP2pEndpointId by mutableStateOf("")
    private var hostFileTransferSupported by mutableStateOf(false)
    private var remoteAudioEnabled by mutableStateOf(true)
    private var fileTransferBanner by mutableStateOf<String?>(null)
    private val videoRootLocation = IntArray(2)
    private var customShortcuts by mutableStateOf<List<VelaShortcut>>(VelaShortcutCodec.defaultShortcuts())

    private data class PendingOutgoingFile(
        val transferId: Long,
        val filename: String,
        val tempFile: File,
        val sizeBytes: Long
    )
    private val pendingOutgoingFiles = ConcurrentHashMap<Long, PendingOutgoingFile>()
    private val nextTransferId = AtomicLong((System.currentTimeMillis() and 0x7FFF_FFFFL).coerceAtLeast(1L))

    // Voice preview capsule (physical-level terminal safety: never auto-Enter!)
    private var voiceCapsuleText by mutableStateOf<String?>(null)
    private var isListeningVoice by mutableStateOf(false)

    // Cross-OS Lock-Screen remote unlock state (macOS Apple RFB + Windows live Winlogon SAS/Biometric)
    private var isMacLocked by mutableStateOf(false)
    private var macScreenSharingAvailable by mutableStateOf(true)
    private var rfbSuggestedUsername by mutableStateOf("")
    private var showRfbUnlockUi by mutableStateOf(false)
    private var showWindowsPasswordDialog by mutableStateOf(false)
    private var windowsUnlockError by mutableStateOf("")
    private var rfbConnecting by mutableStateOf(false)
    private var rfbConnected by mutableStateOf(false)
    private var rfbError by mutableStateOf("")
    private var rfbFrameBitmap by mutableStateOf<ImageBitmap?>(null)
    private var biometricAvailable by mutableStateOf(false)
    private var hasSavedBiometricCredential by mutableStateOf(false)
    private var biometricAttemptedThisLock = false
    private var biometricPromptInFlight = false
    private var pendingAutoBiometricUnlock = false
    private var rfbSessionGeneration: Long = 0L
    private var pendingUnlockRetryChars: CharArray? = null
    private var unlockRetryRunnable: Runnable? = null
    private var autoBiometricRunnable: Runnable? = null

    private var lastSentContainerW: Int = 0
    private var lastSentContainerH: Int = 0
    private var lastSentDisplayW: Int = 0
    private var lastSentDisplayH: Int = 0
    private var lastSentPortrait: Boolean = true
    private var geometryResizeDebounce: Runnable? = null
    private var lastBackPressMs: Long = 0L

    private val recordAudioPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (granted) {
            startVoiceRecognitionInternal()
        } else {
            voiceCapsuleText = ""
            showToast("未授予麦克风权限，可手动输入预览")
        }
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
        VelaNativeClient.initAndroidContext(applicationContext)
        volumeControlStream = AudioManager.STREAM_MUSIC
        applyVelaImmersiveFullscreen()
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            window.colorMode = android.content.pm.ActivityInfo.COLOR_MODE_WIDE_COLOR_GAMUT
        }

        customShortcuts = VelaShortcutPrefs.load(this)
        directTouchMode = VelaAppPrefs.loadDefaultDirectTouch(this)
        remoteAudioEnabled = VelaAppPrefs.isRemoteAudioEnabled(this)
        hardwareCapabilities = VelaHardwareCapabilities.probe(this)
        val initialFormFactor = currentTargetDisplaySpec().formFactor
        preferredRefreshHz = VelaAppPrefs.getPreferredRefreshHz(this)
        displayPlacement = VelaAppPrefs.getDisplayPlacement(this, initialFormFactor)
        clientCursorEnabled = VelaAppPrefs.isClientCursorEnabled(this)
        videoColorMode = VelaAppPrefs.getVideoColorMode(this)
        swapCtrlAndCmd = VelaAppPrefs.isSwapCtrlCmdEnabled(this)
        sessionAutoAcceptFiles = VelaAppPrefs.isAutoAcceptFilesEnabled(this)
        applyPreferredWindowRefreshRate(effectiveTargetRefreshHz())
        inputDispatcher = VsyncInputDispatcher { ev -> dispatchCoalescedInput(ev) }
        audioPlayer = VelaAudioPlayer(initialMuted = !remoteAudioEnabled)
        clipboardBridge = VelaClipboardBridge(
            context = this,
            isEnabled = { isConnected && VelaAppPrefs.isClipboardSyncEnabled(this@SessionActivity) },
            onPushText = { text -> client.sendClipboardPush(text) },
            onPushImage = { mime, b64, hash -> client.sendClipboardImage(mime, b64, hash) }
        )
        isPortrait = resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT

        connectHostId = intent.getStringExtra("host_id").orEmpty().trim()
        connectHostName = intent.getStringExtra("name").orEmpty().ifBlank { "My Computer" }
        val lanIp = intent.getStringExtra("lan_ip").orEmpty()
        val remoteIp = intent.getStringExtra("remote_ip").orEmpty()
        connectLanIp = lanIp.trim()
        connectRemoteIp = remoteIp.trim()
        connectPort = intent.getIntExtra("port", 47890)
        connectPinnedFp = intent.getStringExtra("fingerprint").orEmpty()
        connectP2pEndpointId = intent.getStringExtra("p2p_endpoint_id").orEmpty().trim()
        loadLaunchPreviewSnapshotAsync(connectHostId)
        refreshBiometricVaultState()
        registerNetworkRoamingCallback()
        registerThermalStatusListener()

        connectCandidates = buildList {
            if (lanIp.isNotBlank()) add("$lanIp:$connectPort")
            if (remoteIp.isNotBlank() && remoteIp != lanIp) add("$remoteIp:$connectPort")
        }
        rfbCandidates = VelaRfbClient.buildRfbEndpoints(lanIp, remoteIp)
        val savedHostEntry = VelaHostStore.load(this).hosts.firstOrNull {
            connectHostId.isNotBlank() && it.id == connectHostId
        }
        val intentOs = intent.getStringExtra("host_os").orEmpty().trim()
        val initialOs = savedHostEntry?.normalizedOs?.takeIf { it.isNotBlank() }
            ?: intentOs.takeIf { it.isNotBlank() }
        if (initialOs != null) {
            hostOs = initialOs
        }
        rfbSuggestedUsername = savedHostEntry?.rfbUsername
            ?.takeIf { it.isNotBlank() }
            ?: getSharedPreferences("vela_hosts", Context.MODE_PRIVATE)
                .getString("rfb_username", "")
                .orEmpty()

        ContextCompat.registerReceiver(
            this,
            disconnectReceiver,
            IntentFilter(VelaSessionService.ACTION_DISCONNECT_REQUEST),
            ContextCompat.RECEIVER_NOT_EXPORTED
        )
        disconnectReceiverRegistered = true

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
                initiateConnect(isAutoReconnect = false)
            }

            VelaTheme {
                SessionRootUi()
            }
        }
    }

    override fun onStart() {
        super.onStart()
        acquireLowLatencyWifiLock()
    }

    override fun onResume() {
        super.onResume()
        applyPreferredWindowRefreshRate(effectiveTargetRefreshHz())
        if (pendingAutoBiometricUnlock) {
            pendingAutoBiometricUnlock = false
            val decision = currentLockDecision()
            if (decision.useMacRfb) {
                scheduleAutoBiometricUnlock()
            } else if (decision.canSendSas) {
                scheduleAutoWindowsBiometricUnlock()
            }
        }
    }

    override fun onStop() {
        releaseMousePointerCapture()
        releaseLowLatencyWifiLock()
        super.onStop()
    }

    override fun finish() {
        markIntentionalDisconnect()
        super.finish()
    }

    private fun handleSessionBackPressed() {
        val nowMs = android.os.SystemClock.uptimeMillis()
        val action = SessionBackGuard.decide(
            state = SessionBackGuard.State(
                showWindowsPasswordDialog = showWindowsPasswordDialog,
                showShortcutEditorSheet = showShortcutEditorSheet,
                showMoreSheet = showMoreSheet,
                showWindowsSheet = showWindowsSheet,
                hasVoiceCapsule = voiceCapsuleText != null,
                hasFocusNotice = focusNotice != null,
                isConnected = isConnected,
                isReconnecting = isReconnecting
            ),
            nowMs = nowMs,
            lastBackPressMs = lastBackPressMs
        )
        when (action) {
            SessionBackGuard.Action.DISMISS_WINDOWS_PASSWORD_DIALOG -> {
                showWindowsPasswordDialog = false
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_SHORTCUT_EDITOR -> {
                showShortcutEditorSheet = false
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_MORE_DRAWER -> {
                showMoreSheet = false
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_WINDOWS_DRAWER -> {
                showWindowsSheet = false
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_VOICE_CAPSULE -> {
                runCatching { speechRecognizer?.cancel() }
                isListeningVoice = false
                voiceCapsuleText = null
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.DISMISS_FOCUS_NOTICE -> {
                focusNotice = null
                lastBackPressMs = 0L
            }
            SessionBackGuard.Action.WARN_PRESS_BACK_AGAIN -> {
                lastBackPressMs = nowMs
                showToast("再按一次返回将断开连接", SessionBackGuard.DOUBLE_BACK_WINDOW_MS)
            }
            SessionBackGuard.Action.DISCONNECT_AND_EXIT -> {
                lastBackPressMs = 0L
                finish()
            }
        }
    }

    private fun markIntentionalDisconnect() {
        val alreadyMarked = intentionalDisconnect
        intentionalDisconnect = true
        clearPendingUnlockRetry()
        reconnectBackoff.cancel()
        reconnectRunnable?.let { mainHandler.removeCallbacks(it) }
        reconnectRunnable = null
        if (!alreadyMarked) {
            client.sendDisconnect()
        }
    }

    private fun initiateConnect(isAutoReconnect: Boolean) {
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        val generation = ++connectGeneration
        val savedForSession = if (connectHostId.isNotBlank()) {
            VelaHostStore.load(this).hosts.firstOrNull { it.id == connectHostId }
        } else {
            null
        }
        val effectiveFp = connectPinnedFp.ifBlank {
            savedForSession?.fingerprint.orEmpty()
        }
        val effectiveP2pId = connectP2pEndpointId.ifBlank {
            savedForSession?.p2pEndpointId.orEmpty().trim()
        }
        val p2pEnabled = VelaAppPrefs.isP2pEnabled(this@SessionActivity)
        val customRelayUrl = VelaAppPrefs.getCustomRelayUrl(this@SessionActivity)
        lifecycleScope.launch(Dispatchers.IO) {
            // Wait for any previous session's serial teardown to finish cleanly before dialing.
            try {
                sessionTeardownExecutor.submit {}.get(1500L, TimeUnit.MILLISECONDS)
            } catch (_: Throwable) {
            }
            if (!isAutoReconnect) {
                withContext(Dispatchers.Main) {
                    lastError = ""
                    reconnectExhausted = false
                }
            }
            val ok = client.connectEx(
                endpoints = connectCandidates,
                pinnedFingerprint = effectiveFp,
                p2pEndpointId = effectiveP2pId,
                p2pEnabled = p2pEnabled,
                customRelayUrl = customRelayUrl,
                callback = this@SessionActivity
            )
            if (!ok) {
                mainHandler.post {
                    if (generation != connectGeneration || intentionalDisconnect || isDestroyed || isFinishing) {
                        return@post
                    }
                    isConnected = false
                    if (isAutoReconnect) {
                        scheduleAutoReconnect()
                    } else {
                        isReconnecting = false
                        reconnectExhausted = true
                        if (lastError.isEmpty()) {
                            statusText = "连接失败：请确认电脑已运行 Vela Host (UDP $connectPort)"
                        }
                    }
                }
            }
        }
    }

    private fun scheduleAutoReconnect() {
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        reconnectRunnable?.let { mainHandler.removeCallbacks(it) }
        val delayMs = reconnectBackoff.nextDelayMs()
        if (delayMs == null) {
            isReconnecting = false
            reconnectExhausted = true
            statusText = "连接中断，自动重连失败"
            return
        }
        isReconnecting = true
        reconnectExhausted = false
        val attempt = reconnectBackoff.attemptCount
        val max = reconnectBackoff.maxAttempts
        statusText = "连接中断，正在自动重连 ($attempt/$max)…"
        val task = Runnable {
            if (intentionalDisconnect || isDestroyed || isFinishing || reconnectBackoff.isCancelled) {
                return@Runnable
            }
            initiateConnect(isAutoReconnect = true)
        }
        reconnectRunnable = task
        mainHandler.postDelayed(task, delayMs)
    }

    private fun retryManualReconnect() {
        if (intentionalDisconnect || isDestroyed || isFinishing) return
        reconnectRunnable?.let { mainHandler.removeCallbacks(it) }
        reconnectRunnable = null
        reconnectBackoff.reset()
        isReconnecting = true
        reconnectExhausted = false
        lastError = ""
        statusText = "正在重新连接…"
        initiateConnect(isAutoReconnect = false)
    }

    private fun startSessionForegroundService(remoteAddr: String) {
        // Start dataSync foreground service silently (no intrusive notification dialog on first connect).
        VelaSessionService.start(this, remoteAddr = remoteAddr, hostName = connectHostName)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            applyVelaImmersiveFullscreen()
        } else {
            releaseMousePointerCapture()
        }
    }

    private fun showAmbientBadge(message: String, durationMs: Long = 2200L) {
        ambientBadgeHideRunnable?.let { mainHandler.removeCallbacks(it) }
        ambientBadgeText = message
        val hide = Runnable { ambientBadgeText = null }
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
            if (bmp != null && !hasFirstFrame && !isDestroyed && !isFinishing) {
                withContext(Dispatchers.Main) {
                    if (!hasFirstFrame) {
                        launchPreviewBitmap = bmp
                    }
                }
            }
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

    private val networkRoamingCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            val newHandle = network.networkHandle
            val prevHandle = activeNetworkHandle
            activeNetworkHandle = newHandle
            if (prevHandle == -1L) return
            if (prevHandle != newHandle) {
                handleNetworkRoamingEvent("网络切换")
            }
        }

        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            val isWifi = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
            val isCell = caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
            if (!isWifi && !isCell) return
            val prev = activeTransportIsWifi
            activeTransportIsWifi = isWifi
            if (prev != null && prev != isWifi) {
                handleNetworkRoamingEvent(if (isWifi) "已切至 Wi-Fi" else "已切至移动网络")
            }
        }

        override fun onLost(network: Network) {
            if (activeNetworkHandle == network.networkHandle) {
                activeNetworkHandle = -2L
            }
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
            }
            val request = NetworkRequest.Builder()
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()
            cm.registerNetworkCallback(request, networkRoamingCallback)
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

    private fun handleNetworkRoamingEvent(label: String) {
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing) return@post
            if (isConnected) {
                lifecycleScope.launch(Dispatchers.IO) {
                    val rebound = client.rebindNetwork()
                    withContext(Dispatchers.Main) {
                        if (intentionalDisconnect || isDestroyed || isFinishing) return@withContext
                        if (rebound) {
                            showAmbientBadge("$label · 已平滑迁移", 2000L)
                        } else if (hasConnectedOnce) {
                            reconnectBackoff.onNetworkAvailable()
                            reconnectRunnable?.let { mainHandler.removeCallbacks(it) }
                            reconnectRunnable = null
                            isReconnecting = true
                            reconnectExhausted = false
                            statusText = "$label，正在快速重连…"
                            showToast("$label，正在快速重连…", 1800L)
                            initiateConnect(isAutoReconnect = true)
                        }
                    }
                }
            } else if (hasConnectedOnce || reconnectExhausted || isReconnecting) {
                if (reconnectBackoff.onNetworkAvailable()) {
                    reconnectRunnable?.let { mainHandler.removeCallbacks(it) }
                    reconnectRunnable = null
                    isReconnecting = true
                    reconnectExhausted = false
                    lastError = ""
                    statusText = "$label，正在自动恢复连接…"
                    showToast("$label，正在恢复连接…", 1800L)
                    initiateConnect(isAutoReconnect = true)
                }
            }
        }
    }

    private val thermalStatusListener = PowerManager.OnThermalStatusChangedListener { status ->
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing) return@post
            if (status >= PowerManager.THERMAL_STATUS_SEVERE) {
                if (!thermalThrottled) {
                    thermalThrottled = true
                    applyPreferredWindowRefreshRate(60)
                    if (isConnected) {
                        client.sendRefreshRate(60)
                        client.sendVideoQuality("8bit_420")
                    }
                    showToast("设备温度较高，已切换 60Hz / 8-bit 节能模式", 2600L)
                }
            } else if (status <= PowerManager.THERMAL_STATUS_LIGHT && thermalThrottled) {
                thermalThrottled = false
                val targetHz = effectiveTargetRefreshHz()
                applyPreferredWindowRefreshRate(targetHz)
                if (isConnected) {
                    client.sendRefreshRate(targetHz)
                    client.sendVideoQuality(videoColorMode)
                }
                showAmbientBadge("温度恢复 · ${targetHz}Hz", 2000L)
            }
        }
    }

    private fun registerThermalStatusListener() {
        if (thermalListenerRegistered || Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return
            powerManager = pm
            pm.addThermalStatusListener(thermalStatusListener)
            thermalListenerRegistered = true
        } catch (_: Throwable) {
        }
    }

    private fun unregisterThermalStatusListener() {
        if (!thermalListenerRegistered || Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        thermalListenerRegistered = false
        try {
            powerManager?.removeThermalStatusListener(thermalStatusListener)
        } catch (_: Throwable) {
        }
    }

    private fun releaseMousePointerCapture() {
        try {
            val root = videoRootContainer ?: return
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && root.hasPointerCapture()) {
                root.releasePointerCapture()
            }
        } catch (_: Throwable) {
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applyVelaImmersiveFullscreen()
        val (cw, ch) = currentContainerSize()
        scheduleGeometryResizeCheck(cw, ch)
    }

    private fun showToast(message: String, durationMs: Long = 2200L) {
        toastHideRunnable?.let { mainHandler.removeCallbacks(it) }
        transientToast = message
        val hide = Runnable { transientToast = null }
        toastHideRunnable = hide
        mainHandler.postDelayed(hide, durationMs)
    }

    private fun currentContainerSize(): Pair<Int, Int> {
        val root = videoRootContainer
        if (root != null && root.width > 0 && root.height > 0) {
            return root.width to root.height
        }
        val dm = resources.displayMetrics
        return dm.widthPixels to dm.heightPixels
    }

    private fun currentTargetDisplaySpec(): TargetDisplaySpec {
        val (cw, ch) = currentContainerSize()
        val density = resources.displayMetrics.density
        val preset = VelaAppPrefs.loadDisplayZoomPreset(this)
        return VelaDisplayProfile.computeTargetVirtualDisplay(cw, ch, density, preset)
    }

    private fun isLikelyImeOnlyHeightChange(newW: Int, newH: Int): Boolean {
        if (currentImeBottomPx <= 0 || lastSentContainerW <= 0) return false
        val widthDelta = kotlin.math.abs(newW - lastSentContainerW).toFloat() / lastSentContainerW.toFloat()
        return widthDelta <= 0.05f && newH != lastSentContainerH
    }

    private fun scheduleGeometryResizeCheck(newW: Int, newH: Int) {
        if (!isConnected || orientationLocked || intentionalDisconnect || isDestroyed || isFinishing) return
        if (newW <= 0 || newH <= 0 || lastSentContainerW <= 0 || lastSentContainerH <= 0) return
        if (isLikelyImeOnlyHeightChange(newW, newH)) return
        if (!VelaDisplayProfile.hasMeaningfulGeometryChange(lastSentContainerW, lastSentContainerH, newW, newH)) {
            return
        }

        // 250ms debounce for snappy orientation changes without flapping the host display.
        geometryResizeDebounce?.let { mainHandler.removeCallbacks(it) }
        val task = Runnable {
            if (!isConnected || orientationLocked || intentionalDisconnect || isDestroyed || isFinishing) {
                return@Runnable
            }
            val (cw, ch) = currentContainerSize()
            if (isLikelyImeOnlyHeightChange(cw, ch)) return@Runnable
            val spec = currentTargetDisplaySpec()
            val orientationChanged = spec.isPortrait != lastSentPortrait
            val sizeChanged = spec.pixelWidth != lastSentDisplayW || spec.pixelHeight != lastSentDisplayH
            lastSentContainerW = cw
            lastSentContainerH = ch
            if (!orientationChanged && !sizeChanged) return@Runnable

            lastSentDisplayW = spec.pixelWidth
            lastSentDisplayH = spec.pixelHeight
            lastSentPortrait = spec.isPortrait
            isPortrait = spec.isPortrait
            client.sendOrientation(spec.isPortrait, spec.pixelWidth, spec.pixelHeight, spec.scale)
            val toastMsg = if (orientationChanged) {
                if (spec.isPortrait) "已切换竖屏" else "已切换横屏"
            } else {
                "已适配新屏幕尺寸"
            }
            showToast(toastMsg)
        }
        geometryResizeDebounce = task
        mainHandler.postDelayed(task, GEOMETRY_RESIZE_DEBOUNCE_MS)
    }

    private fun openWindowsOverview() {
        client.requestWindows()
        client.requestWindowThumbnails()
        showWindowsSheet = true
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
        applyViewportLayout(videoSurfaceView, rect)
        applyViewportLayout(videoStillOverlay, rect)
        applyViewportLayout(videoCursorOverlay, rect)
    }

    private fun effectiveTargetRefreshHz(): Int {
        val base = VelaAppPrefs.resolveTargetRefreshHz(preferredRefreshHz, hardwareCapabilities.maxRefreshHz)
        return if (thermalThrottled) minOf(base, 60) else base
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
    }

    private fun attachActiveVideoSurface(surface: Surface) {
        val targetHz = effectiveTargetRefreshHz().toFloat()
        applySurfaceFrameRate(surface, targetHz)
        val attachedNdk = videoDecodeRoute.onSurfaceAvailable(
            surface = surface,
            tryAttachNdk = isConnected,
            attachNdk = { client.attachVideoSurface(it) }
        )
        if (attachedNdk) {
            presenter?.bindExternalSurfaceForTelemetry(surface)
            startNdkTelemetryPolling()
            mainHandler.post {
                videoStillOverlay?.visibility = View.GONE
                if (remoteVideoWidth > 0 && remoteVideoHeight > 0 && currentLockDecision().keepLiveStream) {
                    hasFirstFrame = true
                }
            }
            client.requestKeyframe()
            return
        }
        stopNdkTelemetryPolling()
        presenter?.attachSurface(surface)
    }

    private fun detachActiveVideoSurface() {
        stopNdkTelemetryPolling()
        if (videoDecodeRoute.onSurfaceDestroyed()) {
            client.detachVideoSurface()
        }
        presenter?.detachSurface()
    }

    private fun startNdkTelemetryPolling() {
        ndkTelemetryPollJob?.cancel()
        lastNdkDecodedFrames = 0L
        lastNdkGopId = 0
        lastNdkFrameId = 0
        ndkTelemetryPollJob = lifecycleScope.launch(Dispatchers.Default) {
            while (isActive && videoDecodeRoute.ndkActive && isConnected && !intentionalDisconnect) {
                val stats = client.pollNdkTelemetry()
                if (stats != null && stats.size >= 4) {
                    ndkTelemetryActive.set(true)
                    val totalDecoded = stats[0]
                    val gopId = stats[1].toInt()
                    val frameId = stats[2].toInt()
                    val firstRendered = stats[3] != 0L
                    val w = if (stats.size >= 5) stats[4].toInt() else remoteVideoWidth
                    val h = if (stats.size >= 6) stats[5].toInt() else remoteVideoHeight
                    if (firstRendered && !hasFirstFrame) {
                        withContext(Dispatchers.Main) { hasFirstFrame = true }
                    }
                    val deltaFrames = (totalDecoded - lastNdkDecodedFrames).coerceAtLeast(0L).toInt()
                    if (deltaFrames > 0 || gopId != lastNdkGopId || frameId != lastNdkFrameId) {
                        lastNdkDecodedFrames = totalDecoded
                        lastNdkGopId = gopId
                        lastNdkFrameId = frameId
                        presenter?.onExternalVideoFrameMeta(
                            gopId = gopId,
                            frameId = frameId,
                            width = w,
                            height = h,
                            renderedFramesDelta = deltaFrames
                        )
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
        ndkTelemetryPollJob?.cancel()
        ndkTelemetryPollJob = null
        ndkTelemetryActive.set(false)
    }

    private fun sendCurrentClientCapabilities() {
        val spec = currentTargetDisplaySpec()
        val formFactorStr = when (spec.formFactor) {
            DeviceFormFactor.TABLET -> "tablet"
            DeviceFormFactor.FOLDABLE -> "foldable"
            DeviceFormFactor.PHONE -> "phone"
        }
        client.sendClientCapabilities(
            maxRefreshHz = effectiveTargetRefreshHz(),
            formFactor = formFactorStr,
            displayPlacement = displayPlacement,
            supportsHevc10Bit = hardwareCapabilities.supportsHevc10Bit,
            supportsHevc444 = hardwareCapabilities.supportsHevc444,
            supportsClientCursor = clientCursorEnabled,
            supportsStylus = hardwareCapabilities.supportsStylus
        )
    }

    private fun dispatchCoalescedInput(ev: CoalescedInputEvent) {
        when (ev) {
            is CoalescedInputEvent.PointerMove -> client.sendFastPointerMove(ev.xNorm, ev.yNorm)
            is CoalescedInputEvent.PointerDelta -> client.sendFastPointerDelta(ev.dx, ev.dy)
            is CoalescedInputEvent.Scroll -> client.sendFastScroll(ev.xNorm, ev.yNorm, ev.dx, ev.dy, ev.phase)
            is CoalescedInputEvent.Stylus -> client.sendFastStylus(
                ev.xNorm,
                ev.yNorm,
                ev.pressure,
                ev.tiltX,
                ev.tiltY,
                ev.flags
            )
        }
    }

    private fun applyViewportLayout(view: View?, rect: VideoViewportRect) {
        val v = view ?: return
        val lp = v.layoutParams as? FrameLayout.LayoutParams
        if (lp == null || lp.width != rect.width || lp.height != rect.height || lp.gravity != Gravity.CENTER) {
            v.layoutParams = FrameLayout.LayoutParams(rect.width, rect.height, Gravity.CENTER)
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
        if (targetShift != currentViewportShiftY) {
            android.util.Log.i(
                "Vela",
                "imeShift imeBottom=$currentImeBottomPx focusY=${"%.3f".format(lastFocusYNorm)} shiftY=${targetShift.toInt()} containerH=${root.height}"
            )
        }
        currentViewportShiftY = targetShift
        val targetTy = -targetShift
        listOfNotNull(videoSurfaceView, videoStillOverlay, videoCursorOverlay).forEach { v ->
            v.animate().cancel()
            if (animate) {
                v.animate().translationY(targetTy).setDuration(180L).start()
            } else {
                v.translationY = targetTy
            }
        }
    }

    private fun savePreviewThumbnailAsync(src: Bitmap) {
        try {
            val maxSide = 540
            val scale = minOf(1f, maxSide.toFloat() / maxOf(src.width, src.height).coerceAtLeast(1))
            val outW = (src.width * scale).toInt().coerceAtLeast(1)
            val outH = (src.height * scale).toInt().coerceAtLeast(1)
            val scaled = if (scale < 0.99f) Bitmap.createScaledBitmap(src, outW, outH, true) else src
            val dst = VelaHostStore.previewFileForHost(filesDir, connectHostId)
            val tmp = File(filesDir, "${dst.name}.tmp")
            FileOutputStream(tmp).use { fos ->
                scaled.compress(Bitmap.CompressFormat.JPEG, 82, fos)
            }
            if (scaled !== src) scaled.recycle()
            tmp.renameTo(dst)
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
            SessionLaunchContinuityOverlay()
            SessionStatusAndNoticesOverlay()
            SessionImeAndVoiceOverlay()
            SessionIncomingFileOfferOverlay()
            SessionBottomDockOverlay()
            SessionSheetsOverlay()
            SessionLockAndUnlockOverlay()
        }
    }

    @Composable
    private fun BoxScope.SessionLaunchContinuityOverlay() {
        val lockDecision = WindowsLockUnlockPolicy.resolve(
            hostOs = hostOs,
            locked = isMacLocked,
            screenSharingAvailable = macScreenSharingAvailable
        )
        val visible = !hasFirstFrame && !showRfbUnlockUi && !lockDecision.showWindowsUserModeCard && !reconnectExhausted
        val preview = launchPreviewBitmap

        // Spatial continuity: cross-fade blurred cached last_preview.jpg into the live SurfaceView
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
                if (preview != null) {
                    val blurModifier = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                        Modifier.blur(18.dp)
                    } else {
                        Modifier
                    }
                    Image(
                        bitmap = preview,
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
                    app.vela.android.ui.VelaBrandMark(size = 48.dp)
                    CircularProgressIndicator(
                        color = VelaColors.AccentCyan,
                        strokeWidth = 2.5.dp,
                        modifier = Modifier.size(22.dp)
                    )
                    Text(
                        text = if (!isConnected) "正在连接 $connectHostName…" else "正在准备虚拟副屏…",
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary
                    )
                }
            }
        }
    }

    @Composable
    private fun BoxScope.SessionStatusAndNoticesOverlay() {
        val lockDecision = WindowsLockUnlockPolicy.resolve(
            hostOs = hostOs,
            locked = isMacLocked,
            screenSharingAvailable = macScreenSharingAvailable
        )
        val bannerText = when {
            !isConnected -> statusText
            transientToast != null -> transientToast
            fileTransferBanner != null -> fileTransferBanner
            else -> null
        }

        // Whisper-quiet auto-fading ambient link/sharpness pill (only when no active toast/error banner)
        AnimatedVisibility(
            visible = bannerText == null && isConnected && ambientBadgeText != null && !showRfbUnlockUi,
            enter = fadeIn(tween(220)),
            exit = fadeOut(tween(340)),
            modifier = Modifier
                .align(Alignment.TopCenter)
                .padding(top = if (lockDecision.showWindowsUnlockBar) 64.dp else 10.dp)
        ) {
            Surface(
                color = VelaColors.GlassPill,
                shape = RoundedCornerShape(18.dp),
                border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.28f))
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(6.dp)
                            .background(VelaColors.AccentCyan, CircleShape)
                    )
                    Text(
                        text = ambientBadgeText.orEmpty(),
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary
                    )
                }
            }
        }

        // Transient Status Pill: ONLY shown while connecting, on error, or briefly (2.2s) on mode/orientation switches.
        AnimatedVisibility(
            visible = bannerText != null,
            enter = fadeIn(),
            exit = fadeOut(),
            modifier = Modifier
                .align(Alignment.TopCenter)
                .padding(top = if (lockDecision.showWindowsUnlockBar) 64.dp else 10.dp)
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
                                if (isConnected) VelaColors.ConnectedGreen
                                else if (reconnectExhausted || lastError.isNotEmpty()) VelaColors.DestructiveRed
                                else VelaColors.AccentCyan,
                                CircleShape
                            )
                    )
                    Text(
                        text = bannerText.orEmpty(),
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary
                    )
                    if (!isConnected && reconnectExhausted) {
                        Surface(
                            color = VelaColors.AccentCyan,
                            shape = RoundedCornerShape(12.dp),
                            modifier = Modifier
                                .clip(RoundedCornerShape(12.dp))
                                .clickable { retryManualReconnect() }
                        ) {
                            Text(
                                text = "重新连接",
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.OnAccent,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)
                            )
                        }
                        if (WindowsLockUnlockPolicy.shouldAllowManualRfbUnlock(hostOs, rfbCandidates.isNotEmpty())) {
                            Surface(
                                color = VelaColors.ElevatedSurface,
                                shape = RoundedCornerShape(12.dp),
                                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(12.dp))
                                    .clickable {
                                        rfbError = ""
                                        showRfbUnlockUi = true
                                    }
                            ) {
                                Text(
                                    text = "屏幕共享解锁",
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

        // Focus-Borrow Notice (when Mac physical HID is active <1.5s)
        focusNotice?.let { (reason, nx, ny) ->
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
                    Text(reason, fontSize = 13.sp, color = VelaColors.TextPrimary, modifier = Modifier.weight(1f))
                    TextButton(onClick = {
                        client.sendConfirmFocusBorrow(nx, ny, "Left")
                        focusNotice = null
                    }) { Text("借用焦点", color = VelaColors.AccentCyan) }
                    TextButton(onClick = { focusNotice = null }) {
                        Text("取消", color = VelaColors.TextSecondary)
                    }
                }
            }
        }
    }

    @Composable
    private fun BoxScope.SessionIncomingFileOfferOverlay() {
        val offer = pendingIncomingFileOffer ?: return
        val sizeLabel = if (offer.sizeBytes > 0L) {
            VelaFileTransferUtils.formatByteSize(offer.sizeBytes)
        } else {
            "未知大小"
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
                            text = "收到来自 $connectHostName 的文件",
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
                        onClick = { rejectIncomingFileOffer(offer, "用户已拒绝") },
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        shape = RoundedCornerShape(14.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                        modifier = Modifier.height(34.dp)
                    ) {
                        Text("拒绝", fontSize = 12.sp, color = VelaColors.TextSecondary)
                    }
                    TextButton(
                        onClick = {
                            sessionAutoAcceptFiles = true
                            acceptIncomingFileOffer(offer)
                        },
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 4.dp)
                    ) {
                        Text("本次自动接收", fontSize = 12.sp, color = VelaColors.TextSecondary)
                    }
                    Spacer(Modifier.weight(1f))
                    Button(
                        onClick = { acceptIncomingFileOffer(offer) },
                        colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                        shape = RoundedCornerShape(14.dp),
                        contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                        modifier = Modifier.height(34.dp)
                    ) {
                        Text("接收", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = VelaColors.OnAccent)
                    }
                }
            }
        }
    }

    @Composable
    private fun BoxScope.SessionImeAndVoiceOverlay() {
        val imeVisible = imeVisibleState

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
                        onValueChange = { voiceCapsuleText = it },
                        label = { Text("语音预览（终端防误回车）", fontSize = 12.sp) },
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
                            onClick = {
                                client.sendTextCommit(vText, bracketedPasteIfMultiline = true)
                                voiceCapsuleText = null
                            },
                            colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                            shape = RoundedCornerShape(18.dp)
                        ) { Text("仅填入", color = VelaColors.OnAccent, fontWeight = FontWeight.SemiBold) }
                        OutlinedButton(
                            onClick = {
                                client.sendTextCommit(vText, bracketedPasteIfMultiline = true)
                                client.sendKeyTap(36 /* Return */)
                                voiceCapsuleText = null
                            },
                            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                            shape = RoundedCornerShape(18.dp)
                        ) { Text("填入并回车 ↵", color = VelaColors.TextPrimary) }
                        Spacer(Modifier.weight(1f))
                        TextButton(onClick = { voiceCapsuleText = null }) {
                            Text("取消", color = VelaColors.TextSecondary)
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun BoxScope.SessionBottomDockOverlay() {
        val composeView = LocalView.current
        val imeVisible = imeVisibleState

        // Responsive Floating Liquid Glass Bottom Capsule + Expandable ⌘ Shortcut Strip
        BoxWithConstraints(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .fillMaxWidth()
        ) {
            val isNarrowCover = maxWidth < 380.dp
            val isWideTablet = maxWidth >= 600.dp
            val dockButtonSize = when {
                isNarrowCover -> 36.dp
                isWideTablet -> 42.dp
                else -> 40.dp
            }
            val dockIconSize = if (isNarrowCover) 18.dp else 20.dp
            val dockSpacing = when {
                isNarrowCover -> 1.dp
                isWideTablet -> 6.dp
                else -> 2.dp
            }
            val collapseSize = if (isNarrowCover) 44.dp else 48.dp

            Column(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 12.dp, start = 10.dp, end = 10.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                // Empty Virtual Desktop Smart Prompt (auto-hides once any window is pulled or IME is open)
                AnimatedVisibility(
                    visible = isConnected && windowsList.isNotEmpty() && windowsList.none { it.onVirtual } && dockExpanded && !showShortcutStrip && !imeVisible,
                    enter = fadeIn() + slideInVertically { it / 2 },
                    exit = fadeOut() + slideOutVertically { it / 2 }
                ) {
                    EmptyVirtualDesktopPrompt(
                        windowsList = windowsList,
                        appIcons = appIcons,
                        onClick = {
                            VelaHaptics.tick(composeView)
                            openWindowsOverview()
                        }
                    )
                }

                // Expandable ⌘ Shortcut Strip
                val smartShortcuts = remember(activeAppBundleId, activeAppIsTerminal, customShortcuts) {
                    AppAwareShortcutPresets.forApp(
                        bundleId = activeAppBundleId,
                        isTerminal = activeAppIsTerminal,
                        existing = customShortcuts
                    )
                }
                AnimatedVisibility(
                    visible = dockExpanded && showShortcutStrip && !imeVisible,
                    enter = fadeIn() + slideInVertically { it / 2 },
                    exit = fadeOut() + slideOutVertically { it / 2 }
                ) {
                    Surface(
                        color = VelaColors.GlassPillHigh,
                        shape = RoundedCornerShape(22.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline)
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Row(
                                modifier = Modifier
                                    .weight(1f, fill = false)
                                    .horizontalScroll(rememberScrollState()),
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                customShortcuts.forEach { s ->
                                    KeycapChip(label = s.label) {
                                        VelaHaptics.tick(composeView)
                                        client.sendKeyTap(s.macKeycode, s.modifiers)
                                    }
                                }
                                if (customShortcuts.isNotEmpty() && smartShortcuts.isNotEmpty()) {
                                    Box(
                                        modifier = Modifier
                                            .padding(horizontal = 2.dp)
                                            .width(1.dp)
                                            .height(18.dp)
                                            .background(VelaColors.Divider)
                                    )
                                }
                                smartShortcuts.forEach { s ->
                                    KeycapChip(label = s.label, smartIndicator = true) {
                                        VelaHaptics.tick(composeView)
                                        client.sendKeyTap(s.macKeycode, s.modifiers)
                                    }
                                }
                            }
                            Box(
                                modifier = Modifier
                                    .width(1.dp)
                                    .height(18.dp)
                                    .background(VelaColors.Divider)
                            )
                            Surface(
                                color = VelaColors.AccentCyan.copy(alpha = 0.16f),
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f)),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(10.dp))
                                    .clickable {
                                        releaseMousePointerCapture()
                                        showShortcutEditorSheet = true
                                    }
                            ) {
                                Text(
                                    text = "+ 自定义",
                                    color = VelaColors.AccentCyan,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.Medium,
                                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 7.dp)
                                )
                            }
                        }
                    }
                }

                // Main Liquid Glass Pill + Detached Collapse Circle
                AnimatedVisibility(
                    visible = dockExpanded && !imeVisible,
                    enter = fadeIn() + slideInVertically { it / 2 },
                    exit = fadeOut() + slideOutVertically { it / 2 }
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(if (isNarrowCover) 6.dp else 10.dp)
                    ) {
                        Surface(
                            color = VelaColors.GlassPill,
                            shape = RoundedCornerShape(26.dp),
                            border = BorderStroke(1.dp, VelaColors.Hairline),
                            modifier = Modifier.pointerInput(Unit) {
                                val thresholdPx = 56.dp.toPx()
                                var totalDragX = 0f
                                var triggered = false
                                detectHorizontalDragGestures(
                                    onDragStart = {
                                        totalDragX = 0f
                                        triggered = false
                                    },
                                    onDragEnd = {
                                        totalDragX = 0f
                                        triggered = false
                                    },
                                    onDragCancel = {
                                        totalDragX = 0f
                                        triggered = false
                                    },
                                    onHorizontalDrag = { change, dragAmount ->
                                        totalDragX += dragAmount
                                        if (!triggered && abs(totalDragX) >= thresholdPx) {
                                            triggered = true
                                            change.consume()
                                            val direction = if (totalDragX < 0f) +1 else -1
                                            client.sendSwitchSpace(direction)
                                            VelaHaptics.gestureEnd(composeView)
                                        }
                                    }
                                )
                            }
                        ) {
                            Column(
                                horizontalAlignment = Alignment.CenterHorizontally,
                                modifier = Modifier.padding(
                                    horizontal = if (isNarrowCover) 4.dp else 6.dp,
                                    vertical = 4.dp
                                )
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(dockSpacing)
                                ) {
                                    CapsuleIconButton(
                                        icon = if (directTouchMode) VelaIcons.DirectTouch else VelaIcons.PointerArrow,
                                        contentDescription = if (directTouchMode) "直触模式" else "触控板模式",
                                        active = directTouchMode,
                                        buttonSize = dockButtonSize,
                                        iconSize = dockIconSize,
                                        onClick = {
                                            VelaHaptics.tick(composeView)
                                            directTouchMode = !directTouchMode
                                            showToast(if (directTouchMode) "直触模式" else "触控板模式", 1400L)
                                        }
                                    )
                                    CapsuleIconButton(
                                        icon = VelaIcons.Keyboard,
                                        contentDescription = "输入法",
                                        buttonSize = dockButtonSize,
                                        iconSize = dockIconSize,
                                        onClick = {
                                            VelaHaptics.tick(composeView)
                                            releaseMousePointerCapture()
                                            imeProxyView?.showKeyboard()
                                        }
                                    )
                                    CapsuleIconButton(
                                        icon = VelaIcons.Waveform,
                                        contentDescription = "语音输入",
                                        active = isListeningVoice,
                                        buttonSize = dockButtonSize,
                                        iconSize = dockIconSize,
                                        onClick = {
                                            VelaHaptics.tick(composeView)
                                            releaseMousePointerCapture()
                                            toggleVoiceInput()
                                        }
                                    )
                                    CapsuleAppSwitcherButton(
                                        windowsList = windowsList,
                                        appIcons = appIcons,
                                        activeAppBundleId = activeAppBundleId,
                                        activeAppName = activeAppName,
                                        onClick = {
                                            VelaHaptics.tick(composeView)
                                            releaseMousePointerCapture()
                                            openWindowsOverview()
                                        }
                                    )
                                    CapsuleIconButton(
                                        icon = VelaIcons.CommandKey,
                                        contentDescription = "快捷键",
                                        active = showShortcutStrip,
                                        buttonSize = dockButtonSize,
                                        iconSize = dockIconSize,
                                        onClick = {
                                            VelaHaptics.tick(composeView)
                                            showShortcutStrip = !showShortcutStrip
                                        }
                                    )

                                    Box(
                                        modifier = Modifier
                                            .padding(horizontal = if (isNarrowCover) 2.dp else 4.dp)
                                            .width(1.dp)
                                            .height(20.dp)
                                            .background(VelaColors.Divider)
                                    )

                                    CapsuleIconButton(
                                        icon = VelaIcons.MoreHorizontal,
                                        contentDescription = "更多与连接状态",
                                        buttonSize = dockButtonSize,
                                        iconSize = dockIconSize,
                                        onClick = {
                                            VelaHaptics.tick(composeView)
                                            releaseMousePointerCapture()
                                            showMoreSheet = true
                                        }
                                    )
                                }

                                // Subtle Space-swipe discovery micro-cue (horizontal drag switches desktop Spaces)
                                Row(
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    modifier = Modifier.padding(top = 1.dp, bottom = 1.dp)
                                ) {
                                    Box(
                                        modifier = Modifier
                                            .size(3.dp)
                                            .background(VelaColors.TextTertiary.copy(alpha = 0.55f), CircleShape)
                                    )
                                    Box(
                                        modifier = Modifier
                                            .width(18.dp)
                                            .height(2.5.dp)
                                            .background(VelaColors.TextTertiary.copy(alpha = 0.65f), RoundedCornerShape(2.dp))
                                    )
                                    Box(
                                        modifier = Modifier
                                            .size(3.dp)
                                            .background(VelaColors.TextTertiary.copy(alpha = 0.55f), CircleShape)
                                    )
                                }
                            }
                        }

                        // Detached circular collapse handle
                        Surface(
                            color = VelaColors.GlassPill,
                            shape = CircleShape,
                            border = BorderStroke(1.dp, VelaColors.Hairline),
                            modifier = Modifier
                                .size(collapseSize)
                                .clip(CircleShape)
                                .semantics { contentDescription = "收起工具栏" }
                                .clickable {
                                    VelaHaptics.tick(composeView)
                                    showShortcutStrip = false
                                    dockExpanded = false
                                }
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = VelaIcons.ChevronDown,
                                    contentDescription = "收起工具栏",
                                    tint = VelaColors.TextPrimary,
                                    modifier = Modifier.size(20.dp)
                                )
                            }
                        }
                    }
                }
            }

            // Collapsed Expand Handle: Bottom-center >=48dp touch target — ZERO Android 10+ edge-back conflict!
            AnimatedVisibility(
                visible = !dockExpanded && !imeVisible,
                enter = fadeIn() + slideInVertically { it / 2 },
                exit = fadeOut() + slideOutVertically { it / 2 },
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 6.dp)
            ) {
                Box(
                    modifier = Modifier
                        .width(88.dp)
                        .height(48.dp)
                        .clip(RoundedCornerShape(24.dp))
                        .semantics { contentDescription = "展开工具栏" }
                        .clickable {
                            VelaHaptics.tick(composeView)
                            dockExpanded = true
                        },
                    contentAlignment = Alignment.Center
                ) {
                    Surface(
                        color = VelaColors.GlassPill,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong)
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            Box(
                                modifier = Modifier
                                    .width(26.dp)
                                    .height(3.5.dp)
                                    .background(VelaColors.AccentCyan.copy(alpha = 0.85f), RoundedCornerShape(2.dp))
                            )
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun BoxScope.SessionSheetsOverlay() {
        val composeView = LocalView.current
        // In-window Immersive OLED Bottom Sheets (never opens a separate Dialog window,
        // so Android system status bar and navigation bar stay 100% hidden!).
        ImmersiveOledSheet(
            visible = showMoreSheet,
            maxWidth = 520.dp,
            onDismiss = { showMoreSheet = false }
        ) {
                val hasPulledWindows = windowsList.any { it.onVirtual }
                val pathKind = remember(connectedAddr) { ConnectionPathClassifier.classify(connectedAddr) }
                val primaryStatusLine = if (isConnected) {
                    if (!liveStillActive && liveFps > 0) "已连接 · ${liveFps}fps" else "已连接"
                } else {
                    statusText
                }
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 20.dp)
                        .padding(bottom = 24.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    // Clean connection status card with honest transport path badge
                    Surface(
                        color = VelaColors.CardSurface,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
                        modifier = Modifier.fillMaxWidth()
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp)
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(9.dp)
                                    .background(
                                        if (isConnected) VelaColors.ConnectedGreen else VelaColors.DestructiveRed,
                                        CircleShape
                                    )
                            )
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = primaryStatusLine,
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                                Text(
                                    text = "$connectHostName · ${if (isPortrait) "竖屏" else "横屏"}",
                                    fontSize = 12.sp,
                                    color = VelaColors.TextSecondary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                            if (isConnected) {
                                val badgeColor = if (pathKind.isDirect) VelaColors.ConnectedGreen else Color(0xFFFF9F0A)
                                Surface(
                                    color = badgeColor.copy(alpha = 0.16f),
                                    shape = RoundedCornerShape(10.dp),
                                    border = BorderStroke(1.dp, badgeColor.copy(alpha = 0.4f))
                                ) {
                                    Text(
                                        text = pathKind.label,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = badgeColor,
                                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                                    )
                                }
                            }
                        }
                    }

                    // 1-tap Remote Audio Mute / Unmute chip
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        val audioChipColor = if (remoteAudioEnabled) VelaColors.AccentBlue else VelaColors.TextSecondary
                        Surface(
                            color = if (remoteAudioEnabled) VelaColors.AccentBlue.copy(alpha = 0.16f) else VelaColors.CardSurface,
                            shape = RoundedCornerShape(14.dp),
                            border = BorderStroke(
                                1.dp,
                                if (remoteAudioEnabled) VelaColors.AccentBlue.copy(alpha = 0.45f) else VelaColors.Hairline
                            ),
                            modifier = Modifier
                                .weight(1f)
                                .clip(RoundedCornerShape(14.dp))
                                .clickable { toggleRemoteAudioMute() }
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp)
                            ) {
                                Icon(
                                    imageVector = if (remoteAudioEnabled) VelaIcons.VolumeOn else VelaIcons.VolumeOff,
                                    contentDescription = if (remoteAudioEnabled) "声音开启" else "已静音",
                                    tint = audioChipColor,
                                    modifier = Modifier.size(18.dp)
                                )
                                Text(
                                    text = if (remoteAudioEnabled) "声音开启" else "已静音",
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = if (remoteAudioEnabled) VelaColors.TextPrimary else VelaColors.TextSecondary
                                )
                            }
                        }
                    }

                    // Progressive-disclosure display & input tuning (v0.3 smart defaults, live overrides)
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
                            // Refresh rate: 自动 (120Hz/60Hz) / 60Hz
                            val autoHzLabel = "自动 (${hardwareCapabilities.maxRefreshHz}Hz)"
                            MoreOptionPillRow(
                                label = "刷新率",
                                options = listOf(
                                    0 to autoHzLabel,
                                    60 to "60Hz"
                                ),
                                selectedKey = if (preferredRefreshHz == 60) 60 else 0,
                                onSelect = { selectedHz ->
                                    preferredRefreshHz = selectedHz
                                    VelaAppPrefs.setPreferredRefreshHz(this@SessionActivity, selectedHz)
                                    val resolvedHz = effectiveTargetRefreshHz()
                                    applyPreferredWindowRefreshRate(resolvedHz)
                                    if (isConnected) {
                                        client.sendRefreshRate(resolvedHz)
                                    }
                                    showToast("已切换至 ${resolvedHz}Hz", 1400L)
                                }
                            )

                            // Extended display placement: 右侧拼接 / 左侧拼接 / 独立防误入
                            MoreOptionPillRow(
                                label = "副屏位置",
                                options = listOf(
                                    "right" to "右侧拼接",
                                    "left" to "左侧拼接",
                                    "corner" to "独立防误入"
                                ),
                                selectedKey = displayPlacement,
                                onSelect = { placement ->
                                    displayPlacement = placement
                                    VelaAppPrefs.setTabletDisplayPlacement(this@SessionActivity, placement)
                                    if (isConnected) {
                                        client.sendDisplayPlacement(placement)
                                    }
                                    val label = when (placement) {
                                        "right" -> "右侧拼接"
                                        "left" -> "左侧拼接"
                                        else -> "独立防误入"
                                    }
                                    showToast("副屏位置：$label", 1400L)
                                }
                            )

                            // Video color mode: 自动 / 10-bit / 4:4:4 / 8-bit
                            MoreOptionPillRow(
                                label = "色彩画质",
                                options = listOf(
                                    "auto" to "自动",
                                    "10bit_420" to "10-bit",
                                    "444" to "4:4:4",
                                    "8bit_420" to "8-bit"
                                ),
                                selectedKey = videoColorMode,
                                onSelect = { mode ->
                                    videoColorMode = mode
                                    VelaAppPrefs.setVideoColorMode(this@SessionActivity, mode)
                                    if (isConnected) {
                                        client.sendVideoQuality(mode)
                                    }
                                    val label = when (mode) {
                                        "10bit_420" -> "10-bit"
                                        "444" -> "4:4:4"
                                        "8bit_420" -> "8-bit"
                                        else -> "自动"
                                    }
                                    showToast("色彩画质：$label", 1400L)
                                }
                            )

                            // Local 120Hz zero-latency cursor toggle
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween
                            ) {
                                Text(
                                    text = "本地低延迟光标",
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary
                                )
                                Switch(
                                    checked = clientCursorEnabled,
                                    onCheckedChange = { enabled ->
                                        clientCursorEnabled = enabled
                                        VelaAppPrefs.setClientCursorEnabled(this@SessionActivity, enabled)
                                        videoCursorOverlay?.setCursorEnabled(enabled)
                                        if (isConnected) {
                                            sendCurrentClientCapabilities()
                                        }
                                        showToast(if (enabled) "已开启本地低延迟光标" else "已关闭本地低延迟光标", 1400L)
                                    },
                                    colors = SwitchDefaults.colors(
                                        checkedThumbColor = VelaColors.OnAccent,
                                        checkedTrackColor = VelaColors.AccentCyan,
                                        uncheckedThumbColor = VelaColors.TextSecondary,
                                        uncheckedTrackColor = VelaColors.ElevatedSurface,
                                        uncheckedBorderColor = VelaColors.HairlineStrong
                                    )
                                )
                            }

                            // Configurable Ctrl <-> Cmd remap for external keyboards on macOS
                            if (!WindowsLockUnlockPolicy.isWindowsHost(hostOs)) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.SpaceBetween
                                ) {
                                    Text(
                                        text = "外接键盘 Ctrl ↔ ⌘ 互换",
                                        fontSize = 13.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = VelaColors.TextPrimary
                                    )
                                    Switch(
                                        checked = swapCtrlAndCmd,
                                        onCheckedChange = { enabled ->
                                            swapCtrlAndCmd = enabled
                                            VelaAppPrefs.setSwapCtrlCmdEnabled(this@SessionActivity, enabled)
                                            showToast(
                                                if (enabled) "已开启 Ctrl ↔ ⌘ 互换" else "已恢复默认键位",
                                                1400L
                                            )
                                        },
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
                        }
                    }

                    SheetActionRow(
                        icon = VelaIcons.UploadFile,
                        title = "发送文件到电脑",
                        tint = if (isConnected) VelaColors.TextPrimary else VelaColors.TextTertiary,
                        onClick = {
                            if (!isConnected) {
                                showToast("尚未连接到电脑", 1500L)
                                return@SheetActionRow
                            }
                            showMoreSheet = false
                            try {
                                openDocumentLauncher.launch(arrayOf("*/*"))
                            } catch (_: Throwable) {
                                showToast("无法打开文件选择器", 1800L)
                            }
                        }
                    )

                    SheetActionRow(
                        icon = VelaIcons.Lock,
                        title = if (orientationLocked) "取消方向锁定" else "锁定屏幕方向",
                        tint = if (orientationLocked) VelaColors.AccentBlue else VelaColors.TextPrimary,
                        onClick = {
                            orientationLocked = !orientationLocked
                            showMoreSheet = false
                            showToast(if (orientationLocked) "已锁定屏幕方向" else "已取消方向锁定", 1500L)
                        }
                    )
                    if (hasPulledWindows) {
                        SheetActionRow(
                            icon = VelaIcons.ReturnWindows,
                            title = "全部窗口归位",
                            onClick = {
                                client.returnAllWindows()
                                showMoreSheet = false
                                showToast("已将副屏窗口全部归位", 1600L)
                                mainHandler.postDelayed({ client.requestWindows() }, 350L)
                            }
                        )
                    }
                    SheetActionRow(
                        icon = VelaIcons.CloseX,
                        title = "断开连接",
                        tint = VelaColors.DestructiveRed,
                        onClick = {
                            showMoreSheet = false
                            markIntentionalDisconnect()
                            finish()
                        }
                    )
                }
            }

            // Mission Control Visual Window Overview In-Window OLED Sheet
            ImmersiveOledSheet(
                visible = showWindowsSheet,
                maxWidth = 780.dp,
                onDismiss = { showWindowsSheet = false }
            ) {
                VelaAppSwitcherSheetContent(
                    windowsList = windowsList,
                    appIcons = appIcons,
                    windowThumbnails = windowThumbnails,
                    activeAppBundleId = activeAppBundleId,
                    onRefresh = {
                        client.requestWindows()
                        client.requestWindowThumbnails()
                    },
                    onReturnAll = {
                        VelaHaptics.gestureEnd(composeView)
                        client.returnAllWindows()
                        showWindowsSheet = false
                        showToast("已将副屏应用全部归位", 1600L)
                        mainHandler.postDelayed({ client.requestWindows() }, 350L)
                    },
                    onFocusWindow = { windowId ->
                        VelaHaptics.tick(composeView)
                        client.focusWindow(windowId)
                        showWindowsSheet = false
                    },
                    onReturnWindow = { windowId ->
                        VelaHaptics.gestureEnd(composeView)
                        client.returnWindow(windowId)
                        mainHandler.postDelayed({ client.requestWindows() }, 350L)
                    },
                    onPullWindow = { windowId ->
                        VelaHaptics.gestureEnd(composeView)
                        client.pullWindow(windowId)
                        showWindowsSheet = false
                        mainHandler.postDelayed({ client.requestWindows() }, 350L)
                    }
                )
            }

            // Custom Shortcut Editor In-Window OLED Sheet (zero system bar flash)
            ImmersiveOledSheet(
                visible = showShortcutEditorSheet,
                maxWidth = 520.dp,
                onDismiss = { showShortcutEditorSheet = false }
            ) {
                VelaShortcutEditorSheetContent(
                    shortcuts = customShortcuts,
                    onAddShortcut = { added ->
                        val updated = customShortcuts + added
                        customShortcuts = updated
                        VelaShortcutPrefs.save(this@SessionActivity, updated)
                        showToast("已添加快捷键 ${added.label}", 1400L)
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
                        showToast("已恢复默认快捷键", 1400L)
                    }
                )
            }
    }

    @Composable
    private fun BoxScope.SessionLockAndUnlockOverlay() {
        val lockDecision = WindowsLockUnlockPolicy.resolve(
            hostOs = hostOs,
            locked = isMacLocked,
            screenSharingAvailable = macScreenSharingAvailable
        )
        // macOS Lock-Screen Remote Unlock Overlay (Apple RFB 3.8/3.889 Security Type 30)
            if (showRfbUnlockUi) {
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
                        showToast("已清除已保存的解锁密码", 1600L)
                    },
                    onRetryTypePassword = { pass ->
                        rfbClient.typePasswordUnlock(pass)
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

            // Windows Case A: Live Winlogon Lock-Screen Floating Unlock Bar (SYSTEM Service active)
            if (lockDecision.showWindowsUnlockBar) {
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
                            text = "Windows 锁屏",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextSecondary
                        )
                        Surface(
                            color = VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(16.dp),
                            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                            modifier = Modifier
                                .clip(RoundedCornerShape(16.dp))
                                .clickable { sendWindowsSas() }
                        ) {
                            Text(
                                text = "Ctrl+Alt+Del",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.TextPrimary,
                                modifier = Modifier.padding(horizontal = 11.dp, vertical = 6.dp)
                            )
                        }
                        if (biometricAvailable && hasSavedBiometricCredential) {
                            Surface(
                                color = VelaColors.AccentCyan,
                                shape = RoundedCornerShape(16.dp),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(16.dp))
                                    .clickable { triggerWindowsBiometricDecryptUnlock() }
                            ) {
                                Text(
                                    text = "指纹解锁",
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
                                    showWindowsPasswordDialog = true
                                }
                        ) {
                            Text(
                                text = "输入密码/PIN",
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

            // Windows Case A: Compact in-window Password / PIN input & Biometric Vault save modal
            if (lockDecision.showWindowsUnlockBar && showWindowsPasswordDialog) {
                var winPassword by remember { mutableStateOf("") }
                var rememberBiometric by remember(hasSavedBiometricCredential) { mutableStateOf(false) }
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
                                text = "Windows 密码 / PIN 解锁",
                                fontSize = 18.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = "输入 $connectHostName 的登录密码或 PIN，提交后自动发送回车",
                                fontSize = 13.sp,
                                lineHeight = 18.sp,
                                color = VelaColors.TextSecondary
                            )
                            OutlinedTextField(
                                value = winPassword,
                                onValueChange = { winPassword = it },
                                label = { Text("Windows 密码 / PIN", fontSize = 13.sp) },
                                singleLine = true,
                                visualTransformation = PasswordVisualTransformation(),
                                keyboardOptions = KeyboardOptions(
                                    keyboardType = KeyboardType.Password,
                                    imeAction = ImeAction.Done
                                ),
                                keyboardActions = KeyboardActions(
                                    onDone = {
                                        if (winPassword.isNotEmpty() && !biometricPromptInFlight) {
                                            if (rememberBiometric && biometricAvailable) {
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
                                        .clickable { rememberBiometric = !rememberBiometric }
                                        .padding(vertical = 2.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                                ) {
                                    Checkbox(
                                        checked = rememberBiometric,
                                        onCheckedChange = { rememberBiometric = it },
                                        colors = CheckboxDefaults.colors(
                                            checkedColor = VelaColors.AccentCyan,
                                            uncheckedColor = VelaColors.HairlineStrong,
                                            checkmarkColor = VelaColors.OnAccent
                                        )
                                    )
                                    Text(
                                        text = if (hasSavedBiometricCredential) {
                                            "用指纹 / 面容更新已保存密码/PIN"
                                        } else {
                                            "用指纹 / 面容记住密码/PIN"
                                        },
                                        fontSize = 13.sp,
                                        color = VelaColors.TextSecondary
                                    )
                                }
                            }
                            if (windowsUnlockError.isNotBlank()) {
                                Text(
                                    text = windowsUnlockError,
                                    fontSize = 12.sp,
                                    lineHeight = 17.sp,
                                    color = VelaColors.DestructiveRed
                                )
                            }
                            Button(
                                onClick = {
                                    if (rememberBiometric && biometricAvailable) {
                                        triggerWindowsBiometricEncryptAndUnlock(winPassword)
                                    } else {
                                        submitWindowsUnlockPassword(winPassword)
                                        showWindowsPasswordDialog = false
                                    }
                                },
                                enabled = winPassword.isNotEmpty() && !biometricPromptInFlight,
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
                                    text = "提交解锁",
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
                                            showToast("已清除已保存的解锁凭据", 1600L)
                                        }
                                    ) {
                                        Text(
                                            text = "清除已保存凭据",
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
                                    }
                                ) {
                                    Text("取消", color = VelaColors.TextSecondary, fontSize = 13.sp)
                                }
                            }
                        }
                    }
                }
            }

            // Windows Case B: User/Portable Mode Locked Notice Card (no SYSTEM service, never Apple RFB)
            if (lockDecision.showWindowsUserModeCard) {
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
                                text = "Windows 已锁屏",
                                fontSize = 20.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = VelaColors.TextPrimary,
                                textAlign = TextAlign.Center
                            )
                            Text(
                                text = "当前主机未运行 Vela 系统服务，请在本机解锁，或重新安装时勾选「Vela 系统服务」以开启远程解锁",
                                fontSize = 13.sp,
                                lineHeight = 19.sp,
                                color = VelaColors.TextSecondary,
                                textAlign = TextAlign.Center
                            )
                            Button(
                                onClick = {
                                    client.requestKeyframe()
                                    showToast("已请求刷新画面", 1400L)
                                },
                                colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                                shape = RoundedCornerShape(24.dp),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(48.dp)
                            ) {
                                Text(
                                    text = "刷新画面",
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
                                Text("断开连接", color = VelaColors.DestructiveRed, fontSize = 13.sp)
                            }
                        }
                    }
                }
            }
    }

    @Composable
    private fun BoxScope.ImmersiveOledSheet(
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
    private fun CapsuleIconButton(
        icon: ImageVector,
        contentDescription: String,
        active: Boolean = false,
        buttonSize: Dp = 40.dp,
        iconSize: Dp = 20.dp,
        onClick: () -> Unit
    ) {
        Box(
            modifier = Modifier
                .size(buttonSize)
                .clip(CircleShape)
                .background(if (active) VelaColors.AccentCyan.copy(alpha = 0.24f) else Color.Transparent)
                .semantics { this.contentDescription = contentDescription }
                .clickable(onClick = onClick),
            contentAlignment = Alignment.Center
        ) {
            Icon(
                imageVector = icon,
                contentDescription = contentDescription,
                tint = if (active) VelaColors.AccentCyan else VelaColors.TextPrimary,
                modifier = Modifier.size(iconSize)
            )
        }
    }

    @Composable
    private fun KeycapChip(
        label: String,
        smartIndicator: Boolean = false,
        onClick: () -> Unit
    ) {
        Surface(
            color = VelaColors.ElevatedSurface,
            shape = RoundedCornerShape(10.dp),
            border = BorderStroke(
                1.dp,
                if (smartIndicator) VelaColors.AccentBlue.copy(alpha = 0.4f) else VelaColors.Hairline
            ),
            modifier = Modifier
                .clip(RoundedCornerShape(10.dp))
                .clickable(onClick = onClick)
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 11.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp)
            ) {
                if (smartIndicator) {
                    Box(
                        modifier = Modifier
                            .size(5.dp)
                            .clip(CircleShape)
                            .background(VelaColors.AccentBlue)
                    )
                }
                Text(
                    text = label,
                    color = VelaColors.TextPrimary,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Medium
                )
            }
        }
    }

    @Composable
    private fun SheetActionRow(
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
    private fun <T> MoreOptionPillRow(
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
                        color = if (selected) VelaColors.AccentBlue.copy(alpha = 0.22f) else VelaColors.OledBlack.copy(alpha = 0.45f),
                        shape = RoundedCornerShape(10.dp),
                        border = BorderStroke(
                            1.dp,
                            if (selected) VelaColors.AccentBlue.copy(alpha = 0.65f) else VelaColors.Hairline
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
        }
        this.videoRootContainer = root
        val cornerPx = 14f * ctx.resources.displayMetrics.density

        // Drive IME viewport shift natively on the FrameLayout at 120Hz via WindowInsetsAnimationCompat
        // so keyboard animations NEVER trigger Compose recomposition of VelaVideoSurfaceSlot!
        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val imeBottom = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
            val nowVisible = imeBottom > 0
            if (imeVisibleState != nowVisible) {
                imeVisibleState = nowVisible
                if (nowVisible) {
                    releaseMousePointerCapture()
                }
            }
            if (imeBottom != currentImeBottomPx) {
                currentImeBottomPx = imeBottom
                updateImeViewportShift(animate = false)
            }
            insets
        }
        ViewCompat.setWindowInsetsAnimationCallback(
            root,
            object : WindowInsetsAnimationCompat.Callback(DISPATCH_MODE_CONTINUE_ON_SUBTREE) {
                override fun onProgress(
                    insets: WindowInsetsCompat,
                    runningAnimations: MutableList<WindowInsetsAnimationCompat>
                ): WindowInsetsCompat {
                    val imeBottom = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
                    val nowVisible = imeBottom > 0
                    if (imeVisibleState != nowVisible) {
                        imeVisibleState = nowVisible
                    }
                    if (imeBottom != currentImeBottomPx) {
                        currentImeBottomPx = imeBottom
                        updateImeViewportShift(animate = false)
                    }
                    return insets
                }
            }
        )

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
            setCursorEnabled(clientCursorEnabled)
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
                relayoutVideoViews()
                updateImeViewportShift(animate = false)
                scheduleGeometryResizeCheck(newW, newH)
            }
        }

        val imeProxy = VelaImeProxyView(
            context = ctx,
            onComposingChanged = { c -> mainHandler.post { composingPreview = c } },
            onCommitText = { text ->
                if (rfbConnected && showRfbUnlockUi) {
                    rfbClient.sendText(text)
                } else {
                    client.sendTextCommit(text, bracketedPasteIfMultiline = true)
                }
            },
            onBackspace = { count ->
                if (rfbConnected && showRfbUnlockUi) {
                    repeat(count) { rfbClient.sendKeyTap(VelaRfbClient.KEYSYM_BACKSPACE) }
                } else {
                    repeat(count) { client.sendKeyTap(51 /* Mac Delete/Backspace */) }
                }
            },
            onEnter = {
                if (rfbConnected && showRfbUnlockUi) {
                    rfbClient.sendKeyTap(VelaRfbClient.KEYSYM_RETURN)
                } else {
                    client.sendKeyTap(36 /* Mac Return */)
                }
            }
        ).apply {
            layoutParams = FrameLayout.LayoutParams(1, 1)
        }
        this.imeProxyView = imeProxy

        val p = FrameSurfacePresenter(
            stillOverlayView = stillOverlay,
            onStatsUpdate = { fps, _, _, still ->
                val wasStill = liveStillActive
                liveFps = fps
                liveStillActive = still
                if (still && !wasStill && isConnected && hasFirstFrame) {
                    showAmbientBadge("4:4:4 锐化", 1800L)
                }
            },
            onRequestKeyframe = { client.requestKeyframe() },
            onVideoSizeChanged = { w, h -> updateRemoteVideoSize(w, h) },
            onPreviewBitmapReady = { bmp -> savePreviewThumbnailAsync(bmp) },
            surfaceView = surfaceView,
            initialTargetRefreshHz = effectiveTargetRefreshHz().toFloat()
        )
        this.presenter = p

        surfaceView.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) = attachActiveVideoSurface(holder.surface)
            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) =
                attachActiveVideoSurface(holder.surface)
            override fun surfaceDestroyed(holder: SurfaceHolder) = detachActiveVideoSurface()
        })

        val engine = TouchpadGestureEngine(
            isDirectMode = { directTouchMode },
            getViewportRect = { activeVideoViewport(root) },
            onMoveDelta = { dx, dy ->
                val vp = activeVideoViewport(root)
                if (vp.isValid) {
                    videoCursorOverlay?.applyLocalDelta(dx / vp.width.toFloat(), dy / vp.height.toFloat())
                }
                inputDispatcher?.enqueuePointerDelta(dx, dy) ?: client.sendFastPointerDelta(dx, dy)
            },
            onMoveAbsolute = { x, y ->
                lastFocusYNorm = y
                videoCursorOverlay?.applyLocalPosition(x, y)
                inputDispatcher?.enqueuePointerMove(x, y) ?: client.sendFastPointerMove(x, y)
            },
            onButton = { x, y, btn, down, cur ->
                inputDispatcher?.flushNow()
                if (!cur && down) {
                    lastFocusYNorm = y
                    videoCursorOverlay?.applyLocalPosition(x, y)
                }
                client.sendPointerButton(x, y, btn, down, cur)
            },
            onScroll = { x, y, dx, dy, ph ->
                inputDispatcher?.enqueueScroll(x, y, dx, dy, ph) ?: client.sendFastScroll(x, y, dx, dy, ph)
            },
            onHapticFeedback = { VelaHaptics.longPress(root) },
            density = ctx.resources.displayMetrics.density,
            onSwitchSpace = { direction ->
                inputDispatcher?.flushNow()
                client.sendSwitchSpace(direction)
                VelaHaptics.gestureEnd(root)
            },
            onPinchZoom = { scaleDelta, xNorm, yNorm ->
                inputDispatcher?.flushNow()
                client.sendPinchZoom(scaleDelta, xNorm, yNorm)
            },
            onStylus = { xNorm, yNorm, pressure, tiltX, tiltY, flags, immediate ->
                lastFocusYNorm = yNorm
                videoCursorOverlay?.applyLocalPosition(xNorm, yNorm)
                inputDispatcher?.enqueueStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags, immediate)
                    ?: client.sendFastStylus(xNorm, yNorm, pressure, tiltX, tiltY, flags)
            }
        )
        this.gestureEngine = engine

        // True relative external mouse support via Android Pointer Capture (no edge clamping!)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            root.setOnCapturedPointerListener { _, ev ->
                handleCapturedPointerEvent(root, ev)
            }
        }

        root.setOnTouchListener { _, ev ->
            if (ev.isFromSource(InputDevice.SOURCE_MOUSE)) {
                handleUncapturedMouseTouch(root, ev)
            } else {
                engine.onTouchEvent(ev)
            }
        }
        root.setOnHoverListener { _, ev ->
            if (isRemoteHardwareInputActive()) {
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
        val base = currentViewportRect.let {
            if (it.width > 0 && it.height > 0) it else VideoViewportRect(0, 0, root.width, root.height)
        }
        val shift = currentViewportShiftY.toInt()
        return if (shift > 0) base.copy(top = base.top - shift) else base
    }

    private fun isRemoteHardwareInputActive(): Boolean =
        isConnected &&
            !showRfbUnlockUi &&
            !showWindowsPasswordDialog &&
            !currentLockDecision().showWindowsUserModeCard &&
            voiceCapsuleText == null &&
            !showWindowsSheet &&
            !showMoreSheet &&
            !showShortcutEditorSheet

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
                lastFocusYNorm = ny
                videoCursorOverlay?.applyLocalPosition(nx, ny)
                inputDispatcher?.flushNow()
                val btnState = ev.buttonState
                val btn = when {
                    (btnState and MotionEvent.BUTTON_SECONDARY) != 0 -> "Right"
                    (btnState and MotionEvent.BUTTON_TERTIARY) != 0 -> "Middle"
                    else -> "Left"
                }
                lastUncapturedMouseButtons = btnState
                client.sendPointerButton(nx, ny, btn, true, false)
            }
            MotionEvent.ACTION_MOVE -> {
                lastFocusYNorm = ny
                videoCursorOverlay?.applyLocalPosition(nx, ny)
                inputDispatcher?.enqueuePointerMove(nx, ny) ?: client.sendFastPointerMove(nx, ny)
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                inputDispatcher?.flushNow()
                val btn = when {
                    (lastUncapturedMouseButtons and MotionEvent.BUTTON_SECONDARY) != 0 -> "Right"
                    (lastUncapturedMouseButtons and MotionEvent.BUTTON_TERTIARY) != 0 -> "Middle"
                    else -> "Left"
                }
                lastUncapturedMouseButtons = 0
                client.sendPointerButton(nx, ny, btn, false, false)
            }
        }
        return true
    }

    private fun handleCapturedPointerEvent(root: FrameLayout, ev: MotionEvent): Boolean {
        if (!isRemoteHardwareInputActive()) {
            releaseMousePointerCapture()
            return false
        }
        val viewport = activeVideoViewport(root)
        when (ev.actionMasked) {
            MotionEvent.ACTION_MOVE, MotionEvent.ACTION_HOVER_MOVE -> {
                val dx = ev.x
                val dy = ev.y
                if (dx != 0f || dy != 0f) {
                    if (viewport.isValid) {
                        videoCursorOverlay?.applyLocalDelta(dx / viewport.width.toFloat(), dy / viewport.height.toFloat())
                    }
                    inputDispatcher?.enqueuePointerDelta(dx, dy) ?: client.sendFastPointerDelta(dx, dy)
                }
                return true
            }
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                val action = HardwareInputMapper.resolveCapturedPointerButtonAction(
                    actionMasked = ev.actionMasked,
                    actionButton = ev.actionButton
                ) ?: return true
                inputDispatcher?.flushNow()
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
                    inputDispatcher?.enqueueScroll(0.5f, 0.5f, -hScroll * 48f, vScroll * 48f, "Changed")
                        ?: client.sendFastScroll(0.5f, 0.5f, -hScroll * 48f, vScroll * 48f, "Changed")
                }
                return true
            }
        }
        return true
    }

    @android.annotation.SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (isHardwareKeyboardEvent(event)) {
            // Allow hardware keyboard typing directly on the live Mac RFB Lock-Screen overlay.
            if (showRfbUnlockUi && rfbConnected) {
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

            if (isRemoteHardwareInputActive()) {
                // Allow Ctrl+Alt+G to release captured mouse pointer back to Android.
                if (event.action == KeyEvent.ACTION_DOWN &&
                    event.keyCode == KeyEvent.KEYCODE_G &&
                    (event.metaState and KeyEvent.META_CTRL_ON) != 0 &&
                    (event.metaState and KeyEvent.META_ALT_ON) != 0
                ) {
                    releaseMousePointerCapture()
                    showToast("已释放外接鼠标锁定", 1400L)
                    return true
                }

                // Allow hardware keyboards to compose CJK through Android IME when composing or IME-focused.
                val delegateToIme = HardwareInputMapper.shouldDelegateToImeForCjk(
                    keyCode = event.keyCode,
                    metaState = event.metaState,
                    imeComposingActive = composingPreview.isNotEmpty() || imeProxyView?.isComposing() == true,
                    imeFocusActive = imeVisibleState && imeProxyView?.hasFocus() == true
                )
                if (delegateToIme) {
                    return super.dispatchKeyEvent(event)
                }

                val action = event.action
                if (action == KeyEvent.ACTION_DOWN || action == KeyEvent.ACTION_UP) {
                    val mapped = HardwareInputMapper.mapHardwareKey(
                        keyCode = event.keyCode,
                        metaState = event.metaState,
                        hostOs = hostOs,
                        swapCtrlAndCmd = swapCtrlAndCmd
                    )
                    if (mapped != null) {
                        if (mapped.isModifierOnly && action == KeyEvent.ACTION_DOWN && event.repeatCount > 0) {
                            return true
                        }
                        inputDispatcher?.flushNow()
                        client.sendKey(mapped.macKeycode, mapped.modifiers, action == KeyEvent.ACTION_DOWN)
                        return true
                    }
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        val root = videoRootContainer
        if (isRemoteHardwareInputActive() && root != null) {
            val viewport = activeVideoViewport(root)
            if (viewport.isValid) {
                root.getLocationInWindow(videoRootLocation)
                val localX = event.x - videoRootLocation[0]
                val localY = event.y - videoRootLocation[1]
                val (nx, ny) = viewport.mapTouchToNormalized(localX, localY)

                val isStylus = event.pointerCount > 0 &&
                    StylusTiltConverter.isStylusToolType(event.getToolType(0))
                if (isStylus) {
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
                            val immediate = event.actionMasked != MotionEvent.ACTION_HOVER_MOVE
                            lastFocusYNorm = ny
                            videoCursorOverlay?.applyLocalPosition(nx, ny)
                            inputDispatcher?.enqueueStylus(nx, ny, 0f, tiltX, tiltY, flags, immediate)
                                ?: client.sendFastStylus(nx, ny, 0f, tiltX, tiltY, flags)
                            return true
                        }
                    }
                }

                val isPointer = event.isFromSource(InputDevice.SOURCE_MOUSE) ||
                    (event.source and InputDevice.SOURCE_CLASS_POINTER) == InputDevice.SOURCE_CLASS_POINTER
                if (isPointer) {
                    when (event.actionMasked) {
                        MotionEvent.ACTION_HOVER_MOVE, MotionEvent.ACTION_HOVER_ENTER -> {
                            lastFocusYNorm = ny
                            videoCursorOverlay?.applyLocalPosition(nx, ny)
                            inputDispatcher?.enqueuePointerMove(nx, ny) ?: client.sendFastPointerMove(nx, ny)
                            return true
                        }
                        MotionEvent.ACTION_SCROLL -> {
                            val vScroll = event.getAxisValue(MotionEvent.AXIS_VSCROLL)
                            val hScroll = event.getAxisValue(MotionEvent.AXIS_HSCROLL)
                            if (vScroll != 0f || hScroll != 0f) {
                                inputDispatcher?.enqueueScroll(nx, ny, -hScroll * 48f, vScroll * 48f, "Changed")
                                    ?: client.sendFastScroll(nx, ny, -hScroll * 48f, vScroll * 48f, "Changed")
                            }
                            return true
                        }
                        MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                            val button = HardwareInputMapper.mapMouseActionButton(event.actionButton)
                            if (button != null) {
                                inputDispatcher?.flushNow()
                                val down = event.actionMasked == MotionEvent.ACTION_BUTTON_PRESS
                                if (down) {
                                    lastFocusYNorm = ny
                                    videoCursorOverlay?.applyLocalPosition(nx, ny)
                                }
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
        if (isListeningVoice) {
            speechRecognizer?.stopListening()
            isListeningVoice = false
            return
        }
        if (!SpeechRecognizer.isRecognitionAvailable(this)) {
            voiceCapsuleText = ""
            return
        }
        val hasAudioPermission = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
        if (!hasAudioPermission) {
            recordAudioPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
            return
        }
        startVoiceRecognitionInternal()
    }

    private fun startVoiceRecognitionInternal() {
        val sr = speechRecognizer ?: SpeechRecognizer.createSpeechRecognizer(this).also {
            speechRecognizer = it
        }
        sr.setRecognitionListener(object : RecognitionListener {
            override fun onReadyForSpeech(params: Bundle?) { isListeningVoice = true }
            override fun onBeginningOfSpeech() {}
            override fun onRmsChanged(rmsdB: Float) {}
            override fun onBufferReceived(buffer: ByteArray?) {}
            override fun onEndOfSpeech() { isListeningVoice = false }
            override fun onError(error: Int) { isListeningVoice = false }
            override fun onResults(results: Bundle?) {
                isListeningVoice = false
                val text = results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()
                if (!text.isNullOrBlank()) {
                    voiceCapsuleText = text
                }
            }
            override fun onPartialResults(partialResults: Bundle?) {
                val text = partialResults?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()
                if (!text.isNullOrBlank()) {
                    voiceCapsuleText = text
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

    // MARK: - VelaNativeCallback (called from Rust QUIC tokio threads)

    override fun onConnected(remoteAddr: String, fingerprintHex: String) {
        android.util.Log.i("Vela", "onConnected remote=$remoteAddr")
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing) return@post
            reconnectRunnable?.let { mainHandler.removeCallbacks(it) }
            reconnectRunnable = null
            val wasReconnect = hasConnectedOnce || isReconnecting
            hasConnectedOnce = true
            reconnectBackoff.reset()
            isReconnecting = false
            reconnectExhausted = false
            lastError = ""

            connectedAddr = remoteAddr
            isConnected = true
            val pathKind = ConnectionPathClassifier.classify(remoteAddr)
            val connectedLabel = if (wasReconnect) {
                "已自动重连 · ${pathKind.label}"
            } else {
                "已连接 · ${pathKind.label}"
            }
            statusText = connectedLabel
            showToast(connectedLabel, 1800L)
            mainHandler.postDelayed({
                if (isConnected && !intentionalDisconnect && !isDestroyed && !isFinishing) {
                    showAmbientBadge("${effectiveTargetRefreshHz()}Hz · ${pathKind.label}", 2400L)
                }
            }, 2000L)
            acquireLowLatencyWifiLock()

            audioPlayer?.setMuted(!remoteAudioEnabled)
            if (VelaAppPrefs.isClipboardSyncEnabled(this@SessionActivity)) {
                clipboardBridge?.start()
            }
            lifecycleScope.launch(Dispatchers.IO) {
                client.setDownloadDir(resolveDownloadDir().absolutePath)
            }

            // Persist TOFU fingerprint & migrate any pre-TOFU `lan:<ip>` biometric vault entry cleanly
            if (connectPinnedFp.isBlank() && fingerprintHex.length == 64) {
                val previousVaultKey = currentVaultHostKey()
                connectPinnedFp = fingerprintHex
                val newVaultKey = currentVaultHostKey()
                lifecycleScope.launch(Dispatchers.IO) {
                    VelaHostStore.updateHostMetadata(
                        context = this@SessionActivity,
                        hostId = connectHostId.ifBlank { null },
                        fingerprint = fingerprintHex
                    )
                    VelaCredentialVault.migrateHostKey(
                        context = this@SessionActivity,
                        oldHostKey = previousVaultKey,
                        newHostKey = newVaultKey
                    )
                    refreshBiometricVaultState()
                }
            } else {
                refreshBiometricVaultState()
            }

            startSessionForegroundService(remoteAddr)

            val (cw, ch) = currentContainerSize()
            val spec = currentTargetDisplaySpec()
            lastSentContainerW = cw
            lastSentContainerH = ch
            lastSentDisplayW = spec.pixelWidth
            lastSentDisplayH = spec.pixelHeight
            lastSentPortrait = spec.isPortrait
            isPortrait = spec.isPortrait

            videoDecodeRoute.activeSurface?.takeIf { it.isValid }?.let { surface ->
                attachActiveVideoSurface(surface)
            }

            val sent = client.sendHello(
                clientName = "${Build.MANUFACTURER} ${Build.MODEL}",
                width = spec.pixelWidth,
                height = spec.pixelHeight,
                scale = spec.scale,
                portrait = spec.isPortrait,
                hevc = true
            )
            android.util.Log.i(
                "Vela",
                "sendHello ${spec.pixelWidth}x${spec.pixelHeight}@${spec.scale}x portrait=${spec.isPortrait} form=${spec.formFactor} ok=$sent"
            )
        }
    }

    override fun onDisconnected(reason: String) {
        android.util.Log.w("Vela", "onDisconnected reason=$reason")
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing) return@post
            isConnected = false
            hasFirstFrame = false
            if (videoDecodeRoute.onDisconnected()) {
                client.detachVideoSurface()
            }
            videoCursorOverlay?.clearShapes()
            fileTransferBanner = null
            clipboardBridge?.stop()
            if (!isReconnecting) {
                scheduleAutoReconnect()
            }
        }
    }

    override fun onError(error: String) {
        android.util.Log.e("Vela", "onError error=$error")
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing) return@post
            isConnected = false
            lastError = error
            if (videoDecodeRoute.onDisconnected()) {
                client.detachVideoSurface()
            }
            videoCursorOverlay?.clearShapes()
            fileTransferBanner = null
            clipboardBridge?.stop()
            if (!isReconnecting) {
                statusText = "连接错误: $error"
            }
        }
    }

    override fun onControlJson(json: String) {
        mainHandler.post {
            try {
                val root = JSONObject(json)
                when {
                    root.has("HelloAck") -> {
                        val o = root.getJSONObject("HelloAck")
                        val w = o.optInt("display_width", 0)
                        val h = o.optInt("display_height", 0)
                        updateRemoteVideoSize(w, h)
                        applyPreferredWindowRefreshRate(effectiveTargetRefreshHz())
                        sendCurrentClientCapabilities()
                        if (videoColorMode != VelaAppPrefs.DEFAULT_VIDEO_COLOR_MODE) {
                            client.sendVideoQuality(videoColorMode)
                        }
                        if (videoDecodeRoute.ndkActive && w > 0 && h > 0 && !hasFirstFrame) {
                            mainHandler.postDelayed({
                                if (videoDecodeRoute.ndkActive && isConnected && currentLockDecision().keepLiveStream) {
                                    hasFirstFrame = true
                                }
                            }, 120L)
                        }
                    }
                    root.has("HostCapabilities") -> {
                        val o = root.getJSONObject("HostCapabilities")
                        val resolvedOs = o.optString("host_os").ifBlank { "macos" }
                        val audioSupported = o.optBoolean("audio_supported", false)
                        val p2pEndpointId = o.optString("p2p_endpoint_id", "").trim()
                        val fileTransferSupported = o.optBoolean("file_transfer_supported", false)
                        hostOs = resolvedOs
                        if (WindowsLockUnlockPolicy.isWindowsHost(resolvedOs) && showRfbUnlockUi) {
                            stopRfbUnlock(hideUi = true)
                        }
                        hostAudioSupported = audioSupported
                        hostP2pEndpointId = p2pEndpointId
                        hostFileTransferSupported = fileTransferSupported
                        val p2pChanged = p2pEndpointId.isNotEmpty() && p2pEndpointId != connectP2pEndpointId
                        if (p2pChanged) {
                            connectP2pEndpointId = p2pEndpointId
                        }
                        VelaHostStore.updateHostMetadata(
                            context = this@SessionActivity,
                            hostId = connectHostId.ifBlank { null },
                            p2pEndpointId = if (p2pChanged) p2pEndpointId else null,
                            hostOs = resolvedOs
                        )
                        if (audioSupported) {
                            audioPlayer?.setMuted(!remoteAudioEnabled)
                            client.sendAudioControl(remoteAudioEnabled)
                        }
                    }
                    root.has("ClipboardPush") -> {
                        val o = root.getJSONObject("ClipboardPush")
                        clipboardBridge?.applyRemoteText(o.optString("text"))
                    }
                    root.has("ClipboardImage") -> {
                        val o = root.getJSONObject("ClipboardImage")
                        clipboardBridge?.applyRemoteImage(
                            mime = o.optString("mime"),
                            dataBase64 = o.optString("data_base64"),
                            contentHash = o.optString("content_hash")
                        )
                    }
                    root.has("FileOffer") -> {
                        val o = root.getJSONObject("FileOffer")
                        val transferId = o.optLong("transfer_id", 0L)
                        val safeName = VelaFileTransferUtils.sanitizeFilename(o.optString("filename"))
                        val sizeBytes = o.optLong("size_bytes", 0L)
                        if (transferId > 0L) {
                            if (sizeBytes < 0L || sizeBytes > MAX_INCOMING_FILE_BYTES) {
                                lifecycleScope.launch(Dispatchers.IO) {
                                    client.sendFileResponse(
                                        transferId = transferId,
                                        accepted = false,
                                        reason = "文件超过 512 MB 限制"
                                    )
                                }
                                showToast("已拒绝超大文件：$safeName（上限 512 MB）", 2600L)
                            } else if (sessionAutoAcceptFiles || VelaAppPrefs.isAutoAcceptFilesEnabled(this@SessionActivity)) {
                                acceptIncomingFileOffer(PendingIncomingFileOffer(transferId, safeName, sizeBytes))
                            } else {
                                pendingIncomingFileOffer?.let { previous ->
                                    rejectIncomingFileOffer(previous, "被新文件请求替代", silent = true)
                                }
                                pendingIncomingFileOffer = PendingIncomingFileOffer(transferId, safeName, sizeBytes)
                            }
                        }
                    }
                    root.has("FileResponse") -> {
                        val o = root.getJSONObject("FileResponse")
                        val transferId = o.optLong("transfer_id", 0L)
                        val accepted = o.optBoolean("accepted", false)
                        val reason = o.optString("reason")
                        val pending = pendingOutgoingFiles[transferId]
                        if (pending != null) {
                            if (accepted) {
                                fileTransferBanner = "正在发送 ${pending.filename}…"
                                lifecycleScope.launch(Dispatchers.IO) {
                                    val started = client.sendFile(transferId, pending.tempFile.absolutePath)
                                    if (!started) {
                                        pendingOutgoingFiles.remove(transferId)
                                        pending.tempFile.delete()
                                        withContext(Dispatchers.Main) {
                                            fileTransferBanner = null
                                            showToast("发送失败：当前传输内核未就绪", 2400L)
                                        }
                                    }
                                }
                            } else {
                                pendingOutgoingFiles.remove(transferId)
                                pending.tempFile.delete()
                                fileTransferBanner = null
                                showToast(
                                    if (reason.isNotBlank()) "电脑拒绝接收：$reason" else "电脑已拒绝接收 ${pending.filename}",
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
                        val pending = pendingOutgoingFiles[transferId]
                        if (error.isNotBlank()) {
                            pendingOutgoingFiles.remove(transferId)?.tempFile?.delete()
                            fileTransferBanner = null
                            showToast("文件传输失败：$error", 2800L)
                        } else if (done) {
                            val removed = pendingOutgoingFiles.remove(transferId)
                            removed?.tempFile?.delete()
                            fileTransferBanner = null
                            if (removed != null) {
                                showToast("已发送：${removed.filename}", 2200L)
                            }
                        } else if (totalBytes > 0L) {
                            val pct = ((bytesDone * 100L) / totalBytes).coerceIn(0L, 100L)
                            val label = pending?.filename ?: "文件"
                            fileTransferBanner = "传输中 $label · $pct%"
                        }
                    }
                    root.has("DisplayChanged") -> {
                        val o = root.getJSONObject("DisplayChanged")
                        val w = o.optInt("width", 0)
                        val h = o.optInt("height", 0)
                        updateRemoteVideoSize(w, h)
                    }
                    root.has("FocusRequiredNotice") -> {
                        val o = root.getJSONObject("FocusRequiredNotice")
                        focusNotice = Triple(
                            o.optString("reason"),
                            o.optDouble("x_norm", 0.5).toFloat(),
                            o.optDouble("y_norm", 0.5).toFloat()
                        )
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
                        windowsList = items
                        val activeIds = items.mapTo(HashSet(items.size)) { it.windowId }
                        if (windowThumbnails.keys.any { it !in activeIds }) {
                            windowThumbnails = windowThumbnails.filterKeys { it in activeIds }
                        }
                    }
                    root.has("WindowThumbnailsResponse") -> {
                        val arr = root.getJSONObject("WindowThumbnailsResponse").optJSONArray("thumbnails")
                        if (arr != null && arr.length() > 0) {
                            val entries = ArrayList<Pair<Int, String>>(arr.length())
                            for (i in 0 until arr.length()) {
                                val item = arr.optJSONObject(i) ?: continue
                                val winId = item.optInt("window_id", -1)
                                val jpegBase64 = item.optString("jpeg_base64")
                                if (winId > 0 && jpegBase64.isNotBlank()) {
                                    entries.add(winId to jpegBase64)
                                }
                            }
                            if (entries.isNotEmpty()) {
                                lifecycleScope.launch(Dispatchers.Default) {
                                    val decoded = HashMap<Int, ImageBitmap>(entries.size)
                                    for ((winId, jpegBase64) in entries) {
                                        try {
                                            val bytes = Base64.decode(jpegBase64, Base64.DEFAULT)
                                            val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
                                            if (bmp != null) {
                                                decoded[winId] = bmp.asImageBitmap()
                                            }
                                        } catch (_: Throwable) {
                                        }
                                    }
                                    if (decoded.isNotEmpty()) {
                                        withContext(Dispatchers.Main) {
                                            windowThumbnails = windowThumbnails + decoded
                                        }
                                    }
                                }
                            }
                        }
                    }
                    root.has("AppIconsResponse") -> {
                        val arr = root.getJSONObject("AppIconsResponse").optJSONArray("icons")
                        if (arr != null && arr.length() > 0) {
                            val entries = ArrayList<Pair<String, String>>(arr.length())
                            for (i in 0 until arr.length()) {
                                val item = arr.optJSONObject(i) ?: continue
                                val bundleId = item.optString("bundle_id")
                                val pngBase64 = item.optString("png_base64")
                                if (bundleId.isNotBlank() && pngBase64.isNotBlank()) {
                                    entries.add(bundleId to pngBase64)
                                }
                            }
                            if (entries.isNotEmpty()) {
                                lifecycleScope.launch(Dispatchers.Default) {
                                    val decoded = HashMap<String, ImageBitmap>(entries.size)
                                    for ((bundleId, pngBase64) in entries) {
                                        try {
                                            val bytes = Base64.decode(pngBase64, Base64.DEFAULT)
                                            val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
                                            if (bmp != null) {
                                                decoded[bundleId] = bmp.asImageBitmap()
                                            }
                                        } catch (_: Throwable) {
                                        }
                                    }
                                    if (decoded.isNotEmpty()) {
                                        withContext(Dispatchers.Main) {
                                            appIcons = appIcons + decoded
                                        }
                                    }
                                }
                            }
                        }
                    }
                    root.has("ActiveAppChanged") -> {
                        val o = root.getJSONObject("ActiveAppChanged")
                        activeAppBundleId = o.optString("bundle_id")
                        activeAppName = o.optString("app_name")
                        activeAppIsTerminal = o.optBoolean("is_terminal", false)
                    }
                    root.has("TextInputFocus") -> {
                        val o = root.getJSONObject("TextInputFocus")
                        val active = o.optBoolean("active", false)
                        lastFocusYNorm = o.optDouble("y_norm", lastFocusYNorm.toDouble()).toFloat()
                        if (active) {
                            if (VelaAppPrefs.loadAutoShowKeyboard(this@SessionActivity)) {
                                updateImeViewportShift(animate = true)
                                imeProxyView?.showKeyboard()
                            } else if (currentImeBottomPx > 0) {
                                updateImeViewportShift(animate = true)
                            }
                        } else if (currentImeBottomPx > 0) {
                            updateImeViewportShift(animate = true)
                        }
                    }
                    root.has("ScreenLockState") -> {
                        val o = root.getJSONObject("ScreenLockState")
                        val locked = o.optBoolean("locked", false)
                        val sharingAvail = o.optBoolean("screen_sharing_available", true)
                        val suggestedUser = o.optString("suggested_username").orEmpty()
                        macScreenSharingAvailable = sharingAvail
                        if (suggestedUser.isNotBlank() && rfbSuggestedUsername.isBlank()) {
                            rfbSuggestedUsername = suggestedUser
                        }
                        val decision = WindowsLockUnlockPolicy.resolve(
                            hostOs = hostOs,
                            locked = locked,
                            screenSharingAvailable = sharingAvail
                        )
                        if (locked) {
                            isMacLocked = true
                            windowsUnlockError = ""
                            refreshBiometricVaultState()
                            if (decision.useMacRfb) {
                                hasFirstFrame = false
                                showRfbUnlockUi = true
                                if (rfbConnected) {
                                    // Resume RFB live lock-screen view if the idle keepalive socket is already open
                                    rfbClient.setPaused(false)
                                }
                                if (
                                    hasSavedBiometricCredential &&
                                    biometricAvailable &&
                                    !biometricAttemptedThisLock &&
                                    !rfbConnecting &&
                                    !biometricPromptInFlight
                                ) {
                                    biometricAttemptedThisLock = true
                                    scheduleAutoBiometricUnlock()
                                }
                            } else {
                                // Windows host: NEVER start Apple RFB :5900!
                                if (showRfbUnlockUi || rfbConnected || rfbConnecting) {
                                    stopRfbUnlock(hideUi = true)
                                }
                                if (decision.keepLiveStream) {
                                    // Case A: Windows SYSTEM service active — keep live Winlogon stream visible.
                                    if (videoDecodeRoute.ndkActive && remoteVideoWidth > 0 && remoteVideoHeight > 0) {
                                        hasFirstFrame = true
                                    }
                                    client.requestKeyframe()
                                    if (
                                        decision.canSendSas &&
                                        hasSavedBiometricCredential &&
                                        biometricAvailable &&
                                        !biometricAttemptedThisLock &&
                                        !biometricPromptInFlight
                                    ) {
                                        biometricAttemptedThisLock = true
                                        scheduleAutoWindowsBiometricUnlock()
                                    }
                                } else {
                                    // Case B: Windows user/portable mode — show clean non-RFB informational card.
                                    hasFirstFrame = false
                                    showWindowsPasswordDialog = false
                                    autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
                                    autoBiometricRunnable = null
                                    pendingAutoBiometricUnlock = false
                                    clearPendingUnlockRetry()
                                }
                            }
                        } else {
                            val wasLocked = isMacLocked || showRfbUnlockUi
                            isMacLocked = false
                            showWindowsPasswordDialog = false
                            windowsUnlockError = ""
                            biometricAttemptedThisLock = false
                            autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
                            autoBiometricRunnable = null
                            pendingAutoBiometricUnlock = false
                            clearPendingUnlockRetry()
                            if (wasLocked) {
                                // CRITICAL: Keep the RFB TCP :5900 session silently alive in 0-CPU paused hold!
                                // Closing screensharingd immediately after unlocking a locked Mac causes macOS
                                // screensharingd to auto-relock the screen on disconnect. Closing happens cleanly
                                // when the user disconnects Vela (re-locking the unattended Mac safely).
                                if (rfbConnected) {
                                    rfbClient.setPaused(true)
                                }
                                rfbFrameBitmap = null
                                rfbError = ""
                                showRfbUnlockUi = false
                                if (videoDecodeRoute.ndkActive) {
                                    client.requestKeyframe()
                                    hasFirstFrame = true
                                }
                                showToast(WindowsLockUnlockPolicy.unlockedToastText(hostOs), 1800L)
                            }
                        }
                    }
                }
            } catch (_: Throwable) {
            }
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
                biometricAvailable = strongAvail
                hasSavedBiometricCredential = hasCred
                if (!savedUser.isNullOrBlank() && rfbSuggestedUsername.isBlank()) {
                    rfbSuggestedUsername = savedUser
                }
            }
        }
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
                showToast("正在重试输入锁屏密码…", 1800L)
                lifecycleScope.launch(Dispatchers.IO) {
                    try {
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
        if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)) {
            pendingAutoBiometricUnlock = true
            return
        }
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
                triggerBiometricDecryptUnlock()
            }
        }
        autoBiometricRunnable = r
        // Give the Activity window 180ms to complete launch/focus transition on Chinese ROMs
        // so BiometricPrompt never auto-cancels before window focus settles.
        mainHandler.postDelayed(r, MAC_AUTO_BIOMETRIC_DELAY_MS)
    }

    private fun scheduleAutoWindowsBiometricUnlock() {
        autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
        if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)) {
            pendingAutoBiometricUnlock = true
            return
        }
        val r = Runnable {
            autoBiometricRunnable = null
            val decision = currentLockDecision()
            if (
                isMacLocked &&
                !decision.useMacRfb &&
                decision.canSendSas &&
                hasSavedBiometricCredential &&
                biometricAvailable &&
                !biometricPromptInFlight &&
                !isFinishing &&
                !isDestroyed
            ) {
                triggerWindowsBiometricDecryptUnlock()
            }
        }
        autoBiometricRunnable = r
        mainHandler.postDelayed(r, WINDOWS_AUTO_BIOMETRIC_DELAY_MS)
    }

    private fun triggerBiometricDecryptUnlock() {
        if (biometricPromptInFlight || rfbConnecting || isFinishing || isDestroyed) return
        val hostKey = currentVaultHostKey()
        val cipher = VelaCredentialVault.createDecryptCipher(this, hostKey)
        if (cipher == null) {
            hasSavedBiometricCredential = false
            rfbError = "生物识别密钥已失效，请重新输入密码"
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
                    biometricPromptInFlight = false
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        rfbError = "生物识别校验失败，请手动输入密码"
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
                        rfbError = "已保存密码解密失败，请重新输入"
                        return
                    }
                    val user = VelaCredentialVault.getSavedUsername(this@SessionActivity, hostKey)
                        ?: rfbSuggestedUsername.ifBlank {
                            getSharedPreferences("vela_hosts", Context.MODE_PRIVATE)
                                .getString("rfb_username", "")
                                .orEmpty()
                        }
                    if (user.isBlank()) {
                        VelaCredentialVault.wipeChars(decryptedChars)
                        rfbError = "请先填写 Mac 用户名"
                        return
                    }
                    if (rfbConnected && showRfbUnlockUi) {
                        // Reuse the already-open RFB socket immediately; keep password in CharArray until JNI call.
                        val gen = rfbSessionGeneration
                        val retryCopy = decryptedChars.copyOf()
                        showToast("正在填入密码解锁…", 1600L)
                        lifecycleScope.launch(Dispatchers.IO) {
                            try {
                                rfbClient.setPaused(false)
                                rfbClient.typePasswordUnlock(String(decryptedChars))
                            } finally {
                                VelaCredentialVault.wipeChars(decryptedChars)
                            }
                        }
                        scheduleUnlockRetryWatchdog(gen, retryCopy)
                    } else {
                        startRfbUnlockWithChars(user, decryptedChars, autoType = true)
                    }
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    biometricPromptInFlight = false
                    if (errorCode != BiometricPrompt.ERROR_USER_CANCELED &&
                        errorCode != BiometricPrompt.ERROR_NEGATIVE_BUTTON &&
                        errorCode != BiometricPrompt.ERROR_CANCELED
                    ) {
                        rfbError = "生物识别失败：$errString"
                    }
                }
            }
        )

        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle("解锁 $connectHostName")
            .setSubtitle("验证指纹或面容以自动填入 Mac 登录密码")
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText("手动输入密码")
            .build()

        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            biometricPromptInFlight = false
            rfbError = "无法启动生物识别：${t.message.orEmpty()}"
        }
    }

    private fun triggerBiometricEncryptAndUnlock(
        username: String,
        password: String,
        autoType: Boolean
    ) {
        if (biometricPromptInFlight || rfbConnecting || isFinishing || isDestroyed) return
        val hostKey = currentVaultHostKey()
        val passChars = password.toCharArray()
        val cipher = try {
            VelaCredentialVault.createEncryptCipher(hostKey)
        } catch (t: Throwable) {
            VelaCredentialVault.wipeChars(passChars)
            rfbError = "无法初始化安全密钥：${t.message.orEmpty()}"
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
                    biometricPromptInFlight = false
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        VelaCredentialVault.wipeChars(passChars)
                        rfbError = "生物识别加密失败，请重试"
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
                        rfbError = "保存加密凭据失败：${t.message.orEmpty()}"
                        return
                    }
                    startRfbUnlockWithChars(username, passChars, autoType)
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    biometricPromptInFlight = false
                    VelaCredentialVault.wipeChars(passChars)
                    if (errorCode == BiometricPrompt.ERROR_USER_CANCELED ||
                        errorCode == BiometricPrompt.ERROR_NEGATIVE_BUTTON ||
                        errorCode == BiometricPrompt.ERROR_CANCELED
                    ) {
                        showToast("已取消保存密码，可取消勾选后直接解锁", 2000L)
                    } else {
                        rfbError = "生物识别验证失败：$errString"
                    }
                }
            }
        )

        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle("记住 $connectHostName 解锁密码")
            .setSubtitle("密码仅通过系统硬件密钥加密保存，永不存明文")
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText("取消")
            .build()

        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            biometricPromptInFlight = false
            VelaCredentialVault.wipeChars(passChars)
            rfbError = "无法启动生物识别：${t.message.orEmpty()}"
        }
    }

    private fun startRfbUnlock(username: String, password: String, autoType: Boolean) {
        startRfbUnlockWithChars(username, password.toCharArray(), autoType)
    }

    private fun startRfbUnlockWithChars(username: String, passwordChars: CharArray, autoType: Boolean) {
        if (rfbConnecting) {
            VelaCredentialVault.wipeChars(passwordChars)
            return
        }
        if (rfbCandidates.isEmpty()) {
            VelaCredentialVault.wipeChars(passwordChars)
            rfbError = "未配置 Mac 地址"
            return
        }
        // Persist username only for this host (NEVER persist plaintext password!)
        rfbSuggestedUsername = username
        VelaHostStore.updateHostMetadata(
            context = this@SessionActivity,
            hostId = connectHostId.ifBlank { null },
            rfbUsername = username
        )

        rfbConnecting = true
        rfbError = ""
        rfbFrameBitmap = null
        clearPendingUnlockRetry()
        val gen = ++rfbSessionGeneration
        val retryCopy = if (autoType) passwordChars.copyOf() else null
        lifecycleScope.launch(Dispatchers.IO) {
            val cb = object : VelaRfbCallback {
                override fun onRfbConnected(width: Int, height: Int, serverName: String) {
                    mainHandler.post {
                        if (gen != rfbSessionGeneration) return@post
                        rfbConnecting = false
                        rfbConnected = true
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
                    mainHandler.post {
                        if (gen != rfbSessionGeneration) return@post
                        clearPendingUnlockRetry()
                        VelaCredentialVault.wipeChars(retryCopy)
                        rfbConnecting = false
                        rfbConnected = false
                        rfbFrameBitmap = null
                        rfbError = message
                    }
                }

                override fun onRfbDisconnected(reason: String) {
                    mainHandler.post {
                        if (gen != rfbSessionGeneration) return@post
                        clearPendingUnlockRetry()
                        VelaCredentialVault.wipeChars(retryCopy)
                        rfbConnecting = false
                        rfbConnected = false
                        rfbFrameBitmap = null
                    }
                }
            }
            val ok = try {
                val ephemeralPass = String(passwordChars)
                rfbClient.connect(rfbCandidates, username, ephemeralPass, autoType, cb)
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
                    if (rfbError.isBlank()) {
                        rfbError = "无法连接到 Mac 屏幕共享 (:5900)"
                    }
                }
            }
        }
    }

    private fun currentLockDecision(): LockScreenDecision =
        WindowsLockUnlockPolicy.resolve(
            hostOs = hostOs,
            locked = isMacLocked,
            screenSharingAvailable = macScreenSharingAvailable
        )

    private fun sendWindowsSas() {
        client.sendKey(
            macKeycode = WindowsLockUnlockPolicy.SAS_MAC_KEYCODE,
            modifiers = WindowsLockUnlockPolicy.SAS_MODIFIERS,
            down = true
        )
        client.sendKey(
            macKeycode = WindowsLockUnlockPolicy.SAS_MAC_KEYCODE,
            modifiers = WindowsLockUnlockPolicy.SAS_MODIFIERS,
            down = false
        )
        showToast("已发送 Ctrl+Alt+Del", 1500L)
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
        submitWindowsUnlockPasswordChars(password.toCharArray())
    }

    private fun submitWindowsUnlockPasswordChars(passwordChars: CharArray) {
        if (passwordChars.isEmpty()) {
            VelaCredentialVault.wipeChars(passwordChars)
            return
        }
        clearPendingUnlockRetry()
        val retryCopy = if (isMacLocked && currentLockDecision().canSendSas) {
            passwordChars.copyOf()
        } else {
            null
        }
        sendWindowsUnlockPasswordCharsNow(passwordChars)
        showToast("正在唤醒并解锁 Windows…", 1800L)
        if (retryCopy != null) {
            scheduleWindowsUnlockRetryWatchdog(retryCopy)
        }
    }

    private fun sendWindowsUnlockPasswordCharsNow(passwordChars: CharArray) {
        try {
            client.sendTextCommit(String(passwordChars), bracketedPasteIfMultiline = false)
        } finally {
            VelaCredentialVault.wipeChars(passwordChars)
        }
        val returnDelayMs = maxOf(
            WindowsLockUnlockPolicy.PASSWORD_ENTER_DELAY_MS,
            WINDOWS_UNLOCK_FALLBACK_RETURN_DELAY_MS
        )
        mainHandler.postDelayed({
            if (!isFinishing && !isDestroyed && isConnected && isMacLocked && currentLockDecision().canSendSas) {
                client.sendKeyTap(WindowsLockUnlockPolicy.RETURN_MAC_KEYCODE)
            }
        }, returnDelayMs)
    }

    private fun scheduleWindowsUnlockRetryWatchdog(passwordCopy: CharArray) {
        clearPendingUnlockRetry()
        pendingUnlockRetryChars = passwordCopy
        val r = Runnable {
            unlockRetryRunnable = null
            val retryChars = pendingUnlockRetryChars
            pendingUnlockRetryChars = null
            if (retryChars == null) return@Runnable
            val decision = currentLockDecision()
            if (
                isConnected &&
                isMacLocked &&
                !decision.useMacRfb &&
                decision.canSendSas &&
                !intentionalDisconnect &&
                !isFinishing &&
                !isDestroyed
            ) {
                sendWindowsUnlockPasswordCharsNow(retryChars)
                showToast("正在重试解锁 Windows…", 1800L)
            } else {
                VelaCredentialVault.wipeChars(retryChars)
            }
        }
        unlockRetryRunnable = r
        mainHandler.postDelayed(r, UNLOCK_RETRY_WATCHDOG_MS)
    }

    private fun triggerWindowsBiometricDecryptUnlock() {
        if (biometricPromptInFlight || isFinishing || isDestroyed) return
        val hostKey = currentVaultHostKey()
        val cipher = VelaCredentialVault.createDecryptCipher(this, hostKey)
        if (cipher == null) {
            hasSavedBiometricCredential = false
            windowsUnlockError = "生物识别密钥已失效，请重新输入密码/PIN"
            showWindowsPasswordDialog = true
            return
        }

        biometricPromptInFlight = true
        windowsUnlockError = ""
        val executor = ContextCompat.getMainExecutor(this)
        val prompt = BiometricPrompt(
            this,
            executor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    biometricPromptInFlight = false
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        windowsUnlockError = "生物识别校验失败，请手动输入密码/PIN"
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
                        windowsUnlockError = "已保存凭据解密失败，请重新输入"
                        showWindowsPasswordDialog = true
                        return
                    }
                    submitWindowsUnlockPasswordChars(decryptedChars)
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    biometricPromptInFlight = false
                    if (errorCode != BiometricPrompt.ERROR_USER_CANCELED &&
                        errorCode != BiometricPrompt.ERROR_NEGATIVE_BUTTON &&
                        errorCode != BiometricPrompt.ERROR_CANCELED
                    ) {
                        windowsUnlockError = "生物识别失败：$errString"
                        showToast("生物识别失败：$errString", 2000L)
                    }
                }
            }
        )

        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle("解锁 $connectHostName")
            .setSubtitle("验证指纹或面容以自动填入 Windows 密码/PIN")
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText("手动输入")
            .build()

        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            biometricPromptInFlight = false
            windowsUnlockError = "无法启动生物识别：${t.message.orEmpty()}"
            showWindowsPasswordDialog = true
        }
    }

    private fun triggerWindowsBiometricEncryptAndUnlock(password: String) {
        if (biometricPromptInFlight || isFinishing || isDestroyed) return
        val hostKey = currentVaultHostKey()
        val passChars = password.toCharArray()
        val cipher = try {
            VelaCredentialVault.createEncryptCipher(hostKey)
        } catch (t: Throwable) {
            VelaCredentialVault.wipeChars(passChars)
            windowsUnlockError = "无法初始化安全密钥：${t.message.orEmpty()}"
            return
        }

        biometricPromptInFlight = true
        windowsUnlockError = ""
        val executor = ContextCompat.getMainExecutor(this)
        val prompt = BiometricPrompt(
            this,
            executor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    biometricPromptInFlight = false
                    val authedCipher = result.cryptoObject?.cipher
                    if (authedCipher == null) {
                        VelaCredentialVault.wipeChars(passChars)
                        windowsUnlockError = "生物识别加密失败，请重试"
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
                        windowsUnlockError = "保存加密凭据失败：${t.message.orEmpty()}"
                        return
                    }
                    showWindowsPasswordDialog = false
                    submitWindowsUnlockPasswordChars(passChars)
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    biometricPromptInFlight = false
                    VelaCredentialVault.wipeChars(passChars)
                    if (errorCode == BiometricPrompt.ERROR_USER_CANCELED ||
                        errorCode == BiometricPrompt.ERROR_NEGATIVE_BUTTON ||
                        errorCode == BiometricPrompt.ERROR_CANCELED
                    ) {
                        showToast("已取消保存凭据，可取消勾选后直接提交", 2000L)
                    } else {
                        windowsUnlockError = "生物识别验证失败：$errString"
                    }
                }
            }
        )

        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle("记住 $connectHostName 解锁密码/PIN")
            .setSubtitle("凭据仅通过系统硬件密钥加密保存，永不存明文")
            .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
            .setNegativeButtonText("取消")
            .build()

        try {
            prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(cipher))
        } catch (t: Throwable) {
            biometricPromptInFlight = false
            VelaCredentialVault.wipeChars(passChars)
            windowsUnlockError = "无法启动生物识别：${t.message.orEmpty()}"
        }
    }

    private fun stopRfbUnlock(hideUi: Boolean) {
        rfbSessionGeneration++
        clearPendingUnlockRetry()
        autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
        autoBiometricRunnable = null
        pendingAutoBiometricUnlock = false
        rfbConnecting = false
        rfbConnected = false
        clearPooledRfbBitmaps()
        rfbError = ""
        if (hideUi) {
            showRfbUnlockUi = false
        }
        val rfb = rfbClient
        sessionTeardownExecutor.execute {
            rfb.disconnect()
        }
    }

    override fun onNdkFirstFrame(width: Int, height: Int) {
        ndkTelemetryActive.set(true)
        mainHandler.post {
            if (intentionalDisconnect || isDestroyed || isFinishing) return@post
            if (width > 0 && height > 0) {
                updateRemoteVideoSize(width, height)
            }
            hasFirstFrame = true
        }
    }

    override fun onNdkVideoStats(fps: Int, gopId: Int, frameId: Int, width: Int, height: Int) {
        if (intentionalDisconnect) return
        ndkTelemetryActive.set(true)
        if (!hasFirstFrame && fps > 0) {
            mainHandler.post { hasFirstFrame = true }
        }
        presenter?.onExternalFpsReport(fps, gopId, frameId, width, height)
    }

    override fun onNdkVideoFrameMeta(gopId: Int, frameId: Int, width: Int, height: Int) {
        if (intentionalDisconnect) return
        ndkTelemetryActive.set(true)
        if (!hasFirstFrame) {
            mainHandler.post { hasFirstFrame = true }
        }
        presenter?.onExternalVideoFrameMeta(gopId, frameId, width, height, renderedFramesDelta = 1)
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
        if (intentionalDisconnect) return
        val fallback = videoDecodeRoute.onKotlinVideoFrame { it.isValid }
        if (fallback.shouldDetachNdk) {
            android.util.Log.w("Vela", "NDK video decoder fell back to Kotlin MediaCodec; re-attaching surface")
            stopNdkTelemetryPolling()
            client.detachVideoSurface()
            presenter?.setTargetRefreshHz(effectiveTargetRefreshHz().toFloat())
            fallback.surfaceToReattachToKotlin?.let { surf ->
                val isKeyframe = (flags and 0x01) != 0
                presenter?.attachSurface(surf, requestKeyframe = !isKeyframe)
            }
            if (width > 0 && height > 0) {
                mainHandler.post { updateRemoteVideoSize(width, height) }
            }
        }
        if (!hasFirstFrame) {
            mainHandler.post { hasFirstFrame = true }
        }
        presenter?.submitVideoFrame(gopId, frameId, ptsUs, width, height, codec, flags, payload)
    }

    override fun onStillFrame(
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        format: Int,
        payload: ByteArray
    ) {
        if (intentionalDisconnect) return
        if (!hasFirstFrame) {
            mainHandler.post { hasFirstFrame = true }
        }
        // Display 250ms 4:4:4 BitmapOverlay in Kotlin mode AND seamlessly in NDK mode once NDK
        // telemetry is active so StillFrameGuard clears the overlay immediately on motion resume.
        if (!videoDecodeRoute.ndkActive || ndkTelemetryActive.get()) {
            presenter?.submitStillFrame(gopId, frameId, width, height, payload)
        }
    }

    override fun onCursorUpdate(
        visible: Boolean,
        hotX: Int,
        hotY: Int,
        width: Int,
        height: Int,
        xNorm: Float,
        yNorm: Float,
        shapeHash: Long,
        pngBytes: ByteArray?
    ) {
        val decoded: Bitmap? = if (pngBytes != null && pngBytes.isNotEmpty()) {
            try {
                BitmapFactory.decodeByteArray(pngBytes, 0, pngBytes.size)
            } catch (_: Throwable) {
                null
            }
        } else {
            null
        }
        mainHandler.post {
            videoCursorOverlay?.updateFromHost(
                visible = visible,
                hotX = hotX,
                hotY = hotY,
                width = width,
                height = height,
                xNorm = xNorm,
                yNorm = yNorm,
                shapeHash = shapeHash,
                decodedBitmap = decoded
            )
        }
    }

    private fun toggleRemoteAudioMute() {
        val nextEnabled = !remoteAudioEnabled
        remoteAudioEnabled = nextEnabled
        audioPlayer?.setMuted(!nextEnabled)
        client.sendAudioControl(nextEnabled)
        showToast(if (nextEnabled) "声音已开启" else "已静音", 1400L)
    }

    private fun resolveDownloadDir(): File {
        val base = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: filesDir
        return File(base, "Vela").apply { mkdirs() }
    }

    private fun resolveDisplayName(uri: Uri): String {
        try {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) {
                        val raw = cursor.getString(idx)
                        if (!raw.isNullOrBlank()) {
                            return VelaFileTransferUtils.sanitizeFilename(raw)
                        }
                    }
                }
            }
        } catch (_: Throwable) {
        }
        return VelaFileTransferUtils.sanitizeFilename(uri.lastPathSegment.orEmpty())
    }

    private fun handlePickedOutgoingFile(uri: Uri) {
        if (!isConnected) {
            showToast("尚未连接到电脑", 1600L)
            return
        }
        val filename = resolveDisplayName(uri)
        val transferId = nextTransferId.incrementAndGet()
        fileTransferBanner = "正在准备 $filename…"
        lifecycleScope.launch(Dispatchers.IO) {
            val outDir = File(cacheDir, "outgoing").apply { mkdirs() }
            val tempFile = File(outDir, "${transferId}_$filename")
            try {
                val (sizeBytes, sha256Hex) = contentResolver.openInputStream(uri)?.use { input ->
                    FileOutputStream(tempFile).use { output ->
                        VelaFileTransferUtils.copyAndHash(input, output)
                    }
                } ?: throw IllegalStateException("无法读取所选文件")

                if (sizeBytes <= 0L) {
                    tempFile.delete()
                    withContext(Dispatchers.Main) {
                        fileTransferBanner = null
                        showToast("文件为空，未发送", 2000L)
                    }
                    return@launch
                }

                pendingOutgoingFiles[transferId] = PendingOutgoingFile(
                    transferId = transferId,
                    filename = filename,
                    tempFile = tempFile,
                    sizeBytes = sizeBytes
                )
                val offered = client.sendFileOffer(transferId, filename, sizeBytes, sha256Hex)
                withContext(Dispatchers.Main) {
                    if (offered) {
                        fileTransferBanner = "等待电脑接收 $filename (${VelaFileTransferUtils.formatByteSize(sizeBytes)})…"
                    } else {
                        pendingOutgoingFiles.remove(transferId)
                        tempFile.delete()
                        fileTransferBanner = null
                        showToast("发送文件请求失败", 2000L)
                    }
                }
            } catch (t: Throwable) {
                tempFile.delete()
                withContext(Dispatchers.Main) {
                    fileTransferBanner = null
                    showToast("读取文件失败：${t.message.orEmpty()}", 2400L)
                }
            }
        }
    }

    private fun acceptIncomingFileOffer(offer: PendingIncomingFileOffer) {
        if (pendingIncomingFileOffer?.transferId == offer.transferId) {
            pendingIncomingFileOffer = null
        }
        lifecycleScope.launch(Dispatchers.IO) {
            client.setDownloadDir(resolveDownloadDir().absolutePath)
            client.sendFileResponse(offer.transferId, accepted = true, reason = "")
        }
        val sizeLabel = if (offer.sizeBytes > 0L) {
            " (${VelaFileTransferUtils.formatByteSize(offer.sizeBytes)})"
        } else {
            ""
        }
        fileTransferBanner = "正在接收 ${offer.filename}$sizeLabel…"
        showToast("开始接收文件：${offer.filename}", 1800L)
    }

    private fun rejectIncomingFileOffer(
        offer: PendingIncomingFileOffer,
        reason: String,
        silent: Boolean = false
    ) {
        if (pendingIncomingFileOffer?.transferId == offer.transferId) {
            pendingIncomingFileOffer = null
        }
        lifecycleScope.launch(Dispatchers.IO) {
            client.sendFileResponse(offer.transferId, accepted = false, reason = reason)
        }
        if (!silent) {
            showToast("已拒绝接收 ${offer.filename}", 1600L)
        }
    }

    private fun exportToPublicDownloads(sourceFile: File): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q || !sourceFile.isFile) return false
        return try {
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, VelaFileTransferUtils.sanitizeFilename(sourceFile.name))
                put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/Vela")
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val resolver = contentResolver
            val itemUri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return false
            val stream = resolver.openOutputStream(itemUri)
            if (stream == null) {
                resolver.delete(itemUri, null, null)
                return false
            }
            stream.use { out ->
                sourceFile.inputStream().use { input -> input.copyTo(out) }
            }
            values.clear()
            values.put(MediaStore.Downloads.IS_PENDING, 0)
            resolver.update(itemUri, values, null, null)
            // Delete internal staging file immediately after verified MediaStore export (prevents 2x disk bloat).
            runCatching { sourceFile.delete() }
            true
        } catch (_: Throwable) {
            false
        }
    }

    override fun onAudioFrame(
        seq: Int,
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        codec: Int,
        payload: ByteArray
    ) {
        if (intentionalDisconnect) return
        audioPlayer?.enqueueFrame(seq, ptsUs, sampleRate, channels, codec, payload)
    }

    override fun onFileReceived(
        transferId: Long,
        path: String,
        sizeBytes: Long,
        sha256Hex: String
    ) {
        val file = File(path)
        val displayName = VelaFileTransferUtils.sanitizeFilename(file.name)
        lifecycleScope.launch(Dispatchers.IO) {
            exportToPublicDownloads(file)
            withContext(Dispatchers.Main) {
                fileTransferBanner = null
                val sizeLabel = if (sizeBytes > 0L) {
                    " (${VelaFileTransferUtils.formatByteSize(sizeBytes)})"
                } else {
                    ""
                }
                showToast("已接收：$displayName$sizeLabel · Downloads/Vela", 3200L)
            }
        }
    }

    override fun onDestroy() {
        markIntentionalDisconnect()
        stopNdkTelemetryPolling()
        releaseMousePointerCapture()
        unregisterNetworkRoamingCallback()
        unregisterThermalStatusListener()
        releaseLowLatencyWifiLock()
        clearPendingUnlockRetry()
        autoBiometricRunnable?.let { mainHandler.removeCallbacks(it) }
        autoBiometricRunnable = null
        ambientBadgeHideRunnable?.let { mainHandler.removeCallbacks(it) }
        ambientBadgeHideRunnable = null
        clearPooledRfbBitmaps()
        clipboardBridge?.release()
        clipboardBridge = null
        audioPlayer?.release()
        audioPlayer = null
        for (pending in pendingOutgoingFiles.values) {
            pending.tempFile.delete()
        }
        pendingOutgoingFiles.clear()
        if (disconnectReceiverRegistered) {
            disconnectReceiverRegistered = false
            try {
                unregisterReceiver(disconnectReceiver)
            } catch (_: Throwable) {
            }
        }
        VelaSessionService.stop(this)
        super.onDestroy()
        geometryResizeDebounce?.let { mainHandler.removeCallbacks(it) }
        toastHideRunnable?.let { mainHandler.removeCallbacks(it) }
        inputDispatcher?.release()
        inputDispatcher = null
        if (videoDecodeRoute.onSurfaceDestroyed()) {
            client.detachVideoSurface()
        }
        videoCursorOverlay?.clearShapes()
        speechRecognizer?.destroy()
        gestureEngine?.release()
        presenter?.release()
        val nativeClient = client
        val nativeRfb = rfbClient
        sessionTeardownExecutor.execute {
            nativeRfb.disconnect()
            nativeClient.disconnect()
        }
    }
}
