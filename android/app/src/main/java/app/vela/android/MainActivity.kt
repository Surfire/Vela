package app.vela.android

import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.BitmapFactory
import android.os.Bundle
import androidx.activity.compose.setContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.lifecycleScope
import app.vela.android.diagnostics.VelaDiagnosticLog
import app.vela.android.input.GesturePreset
import app.vela.android.prefs.DisplayZoomPreset
import app.vela.android.prefs.HomeHostCardModel
import app.vela.android.prefs.HomeHostHierarchy
import app.vela.android.prefs.HomeHostPrimaryAction
import app.vela.android.prefs.HomeHostStatus
import app.vela.android.prefs.HomePreferencesSnapshot
import app.vela.android.prefs.SavedVelaHost
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.prefs.VelaHostStore
import app.vela.android.security.VelaCredentialVault
import app.vela.android.service.KeepaliveHealthStatus
import app.vela.android.service.VelaSessionService
import app.vela.android.transport.DiscoveredVelaHost
import app.vela.android.transport.UsbTransportMode
import app.vela.android.transport.VelaMdnsBrowser
import app.vela.android.transport.VelaPairingPayload
import app.vela.android.transport.resolveEphemeralMdnsLanHints
import app.vela.android.ui.CameraFreePairingDialog
import app.vela.android.ui.LocalVelaEditorialPalette
import app.vela.android.ui.VelaBrandMark
import app.vela.android.ui.VelaColors
import app.vela.android.ui.VelaDeviceFormFactor
import app.vela.android.ui.VelaEditorialPalette
import app.vela.android.ui.VelaHaptics
import app.vela.android.ui.VelaHomeTheme
import app.vela.android.ui.VelaIcons
import app.vela.android.ui.VelaLoveGeminiColophon
import app.vela.android.ui.VelaQrScannerOverlay
import app.vela.android.ui.VelaTvMetrics
import app.vela.android.ui.applyVelaEdgeToEdge
import app.vela.android.ui.gesturePresetShortLabel
import app.vela.android.ui.gesturePresetSubtitle
import app.vela.android.ui.requestTvKeyboardInputMode
import app.vela.android.ui.velaTvFocusable
import app.vela.android.update.VelaAndroidRelease
import app.vela.android.update.VelaDownloadProgress
import app.vela.android.update.VelaUpdateChannel
import app.vela.android.update.VelaUpdateChecker
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File

class MainActivity : FragmentActivity() {
    private var previewRefreshNonce by mutableIntStateOf(0)
    private var openQrRequestNonce by mutableIntStateOf(0)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        VelaDiagnosticLog.init(applicationContext)
        applyVelaEdgeToEdge()
        consumeOpenQrExtra(intent)

        setContent {
            val isDark = isSystemInDarkTheme()
            SideEffect {
                applyVelaEdgeToEdge(lightSystemBars = !isDark)
            }
            VelaHomeTheme(darkTheme = isDark) {
                VelaHomeScreen(
                    refreshNonce = previewRefreshNonce,
                    openQrRequestNonce = openQrRequestNonce,
                    loadPreviewForHost = { hostId -> loadPreviewSnapshot(hostId) },
                    onConnectHost = { host, ephemeralLanHints ->
                        val appCtx = applicationContext
                        lifecycleScope.launch(Dispatchers.IO) {
                            runCatching { VelaHostStore.selectHost(appCtx, host.id) }
                        }
                        val intent = Intent(this, SessionActivity::class.java).apply {
                            addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                            putExtra("host_id", host.id)
                            putExtra("name", host.name.trim().ifEmpty { "My Computer" })
                            putExtra("lan_ip", host.lanIp.trim())
                            putExtra("remote_ip", host.remoteIp.trim())
                            putExtra("port", host.port)
                            putExtra("fingerprint", host.fingerprint.trim())
                            putExtra("p2p_endpoint_id", host.p2pEndpointId.trim())
                            putExtra("host_os", host.normalizedOs)
                            if (host.ipv6Ip.isNotBlank()) {
                                putExtra("ipv6_ip", host.ipv6Ip)
                            }
                            if (host.globalIpv6s.isNotEmpty()) {
                                putStringArrayListExtra(
                                    SessionActivity.EXTRA_GLOBAL_IPV6S,
                                    ArrayList(host.globalIpv6s)
                                )
                            }
                            if (host.pairingToken.isNotBlank()) {
                                putExtra("pairing_token", host.pairingToken.trim())
                            }
                            if (ephemeralLanHints.isNotEmpty()) {
                                putStringArrayListExtra(
                                    SessionActivity.EXTRA_EPHEMERAL_LAN_HINTS,
                                    ArrayList(ephemeralLanHints)
                                )
                            }
                        }
                        startActivity(intent)
                    }
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        consumeOpenQrExtra(intent)
    }

    private fun consumeOpenQrExtra(intent: Intent?) {
        if (intent?.getBooleanExtra(EXTRA_OPEN_QR_SCANNER, false) == true) {
            intent.removeExtra(EXTRA_OPEN_QR_SCANNER)
            openQrRequestNonce++
        }
    }

    override fun onResume() {
        super.onResume()
        previewRefreshNonce++
    }

    private fun loadPreviewSnapshot(hostId: String?): ImageBitmap? {
        return try {
            val perHost = VelaHostStore.previewFileForHost(filesDir, hostId)
            val file = when {
                perHost.exists() && perHost.length() > 0L -> perHost
                else -> {
                    val legacy = File(filesDir, PREVIEW_SNAPSHOT_FILENAME)
                    if (legacy.exists() && legacy.length() > 0L && hostId == "legacy-host-1") legacy else null
                }
            } ?: return null
            BitmapFactory.decodeFile(file.absolutePath)?.asImageBitmap()
        } catch (_: Throwable) {
            null
        }
    }

    companion object {
        const val PREVIEW_SNAPSHOT_FILENAME = "last_preview.jpg"
        const val EXTRA_OPEN_QR_SCANNER = "open_qr_scanner"
    }
}

internal fun resolveVaultKeysForHostDeletion(
    persistedHost: SavedVelaHost?,
    formVaultKey: String
): Set<String> = buildSet {
    persistedHost?.let { host ->
        add(
            VelaCredentialVault.resolveHostKey(
                fingerprint = host.fingerprint,
                lanIp = host.lanIp,
                remoteIp = host.remoteIp,
                hostName = host.name
            )
        )
    }
    val cleanForm = formVaultKey.trim()
    if (cleanForm.isNotEmpty()) {
        add(cleanForm)
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun VelaHomeScreen(
    refreshNonce: Int,
    openQrRequestNonce: Int,
    loadPreviewForHost: (String?) -> ImageBitmap?,
    onConnectHost: (SavedVelaHost, List<String>) -> Unit,
    homeTopActiveBannerSlot: (@Composable () -> Unit)? = null,
    homeSecondarySlot: (@Composable () -> Unit)? = null
) {
    val palette = LocalVelaEditorialPalette.current
    val context = LocalContext.current
    val hostView = LocalView.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val coroutineScope = rememberCoroutineScope()

    var hostSnapshot by remember { mutableStateOf(VelaHostStore.Snapshot(emptyList(), null)) }
    var isInitialLoadComplete by remember { mutableStateOf(false) }
    var userManuallySelectedHost by remember { mutableStateOf(false) }
    var manualSelectedHostId by remember { mutableStateOf<String?>(null) }

    // Bottom-sheet form fields: `editingHostId == null` adds a brand-new computer; non-null edits that saved host.
    var editingHostId by remember { mutableStateOf<String?>(null) }
    var formName by remember { mutableStateOf("") }
    var formLanIp by remember { mutableStateOf("") }
    var formRemoteIp by remember { mutableStateOf("") }
    var formPort by remember { mutableStateOf("47890") }
    var formFingerprint by remember { mutableStateOf("") }
    var formP2pEndpointId by remember { mutableStateOf("") }
    var formHostOs by remember { mutableStateOf("") }

    var homePrefs by remember { mutableStateOf(HomePreferencesSnapshot()) }
    var zoomPreset by remember { mutableStateOf(homePrefs.zoomPreset) }
    var defaultDirectTouch by remember { mutableStateOf(homePrefs.defaultDirectTouch) }
    var touchpadConfig by remember { mutableStateOf(homePrefs.touchpadConfig) }
    var autoShowKeyboard by remember { mutableStateOf(homePrefs.autoShowKeyboard) }
    var remoteAudioEnabled by remember { mutableStateOf(homePrefs.remoteAudioEnabled) }
    var clipboardSyncEnabled by remember { mutableStateOf(homePrefs.clipboardSyncEnabled) }
    var swapCtrlCmdEnabled by remember { mutableStateOf(homePrefs.swapCtrlCmdEnabled) }
    var autoAcceptFilesEnabled by remember { mutableStateOf(homePrefs.autoAcceptFilesEnabled) }
    var keepaliveHealth by remember {
        mutableStateOf(
            KeepaliveHealthStatus(
                notificationsGranted = true,
                ignoringBatteryOptimizations = true,
                fgsRunning = false
            )
        )
    }
    var p2pEnabled by remember { mutableStateOf(homePrefs.p2pEnabled) }
    var customRelayUrl by remember { mutableStateOf(homePrefs.customRelayUrl) }
    var usbTransportMode by remember { mutableStateOf(homePrefs.usbTransportMode) }
    var updateChannel by remember { mutableStateOf(VelaUpdateChannel.fromKey(homePrefs.updateChannelKey)) }
    var showAdvancedNetwork by remember { mutableStateOf(false) }
    var showManualHostForm by remember { mutableStateOf(false) }

    // Off-main-thread load & resume reload: zero synchronous SharedPreferences / JSON I/O in composition.
    // Reloads saved hosts, session-mutated preferences, and keepalive health on every resume!
    LaunchedEffect(refreshNonce) {
        val (loadedHosts, loadedPrefs, loadedKeepalive) = withContext(Dispatchers.IO) {
            Triple(
                VelaHostStore.load(context),
                VelaAppPrefs.loadHomeSnapshot(context),
                VelaSessionService.inspectKeepaliveHealth(context)
            )
        }
        hostSnapshot = loadedHosts
        homePrefs = loadedPrefs
        zoomPreset = loadedPrefs.zoomPreset
        defaultDirectTouch = loadedPrefs.defaultDirectTouch
        touchpadConfig = loadedPrefs.touchpadConfig
        autoShowKeyboard = loadedPrefs.autoShowKeyboard
        remoteAudioEnabled = loadedPrefs.remoteAudioEnabled
        clipboardSyncEnabled = loadedPrefs.clipboardSyncEnabled
        swapCtrlCmdEnabled = loadedPrefs.swapCtrlCmdEnabled
        autoAcceptFilesEnabled = loadedPrefs.autoAcceptFilesEnabled
        keepaliveHealth = loadedKeepalive
        p2pEnabled = loadedPrefs.p2pEnabled
        customRelayUrl = loadedPrefs.customRelayUrl
        usbTransportMode = loadedPrefs.usbTransportMode
        updateChannel = VelaUpdateChannel.fromKey(loadedPrefs.updateChannelKey)
        userManuallySelectedHost = false
        manualSelectedHostId = loadedHosts.selectedHostId
        isInitialLoadComplete = true
    }

    val savedHosts = hostSnapshot.hosts
    val hostOrdering = remember(savedHosts, manualSelectedHostId, userManuallySelectedHost, hostSnapshot.selectedHostId) {
        HomeHostHierarchy.orderHostsForResume(
            hosts = savedHosts,
            explicitSelectedHostId = if (userManuallySelectedHost) manualSelectedHostId else hostSnapshot.selectedHostId,
            preferExplicitSelection = userManuallySelectedHost
        )
    }
    val selectedHost = hostOrdering.heroHost
    val remainingSavedHosts = hostOrdering.remainingHosts

    // Off-main-thread cached preview snapshot decode (zero synchronous BitmapFactory.decodeFile on Main).
    var previewBitmap by remember { mutableStateOf<ImageBitmap?>(null) }
    var previewBitmapHostId by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(refreshNonce, selectedHost?.id) {
        val targetHostId = selectedHost?.id
        if (targetHostId.isNullOrBlank()) {
            previewBitmap = null
            previewBitmapHostId = null
            return@LaunchedEffect
        }
        if (previewBitmapHostId != targetHostId) {
            previewBitmap = null
            previewBitmapHostId = targetHostId
        }
        val decoded = withContext(Dispatchers.IO) {
            loadPreviewForHost(targetHostId)
        }
        if (selectedHost?.id == targetHostId) {
            previewBitmap = decoded
            previewBitmapHostId = targetHostId
        }
    }

    // R1.2: Lifecycle-scoped LAN mDNS discovery (active ONLY while Home screen is resumed)
    val mdnsBrowser = remember(context) { VelaMdnsBrowser(context) }
    val discoveredHosts by mdnsBrowser.hosts.collectAsState()
    DisposableEffect(lifecycleOwner, mdnsBrowser) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> mdnsBrowser.start()
                Lifecycle.Event.ON_PAUSE -> mdnsBrowser.stop()
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        if (lifecycleOwner.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)) {
            mdnsBrowser.start()
        }
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
            mdnsBrowser.stop()
        }
    }

    // Security invariant: unauthenticated LAN mDNS broadcasts (even with `fullfp`) MUST NEVER
    // overwrite persisted `SavedVelaHost.lanIp` or `hostOs`. Instead, matching mDNS IPs are
    // supplied purely as ephemeral Happy Eyeballs QUIC dial hints at connect time, and the
    // verified LAN IP is persisted ONLY post-mTLS inside `SessionActivity.onSlotConnected`.
    fun connectSavedHost(host: SavedVelaHost) {
        val hints = resolveEphemeralMdnsLanHints(
            savedFingerprint = host.fingerprint,
            currentLanIp = host.lanIp,
            port = host.port,
            discoveredHosts = discoveredHosts
        )
        onConnectHost(host, hints)
    }

    // Unpaired LAN computers discovered via mDNS (shown even when 1+ hosts are already paired!)
    val unpairedDiscoveredHosts = remember(discoveredHosts, savedHosts) {
        discoveredHosts.filter { disc ->
            savedHosts.none { saved ->
                disc.matchesSavedFingerprint(saved.fingerprint) ||
                    (disc.lanIp.isNotBlank() && saved.lanIp == disc.lanIp && saved.port == disc.port)
            }
        }
    }

    // R1.4: Update channel & 24h throttled background check (zero startup hot-path blocking)
    var availableRelease by remember { mutableStateOf<VelaAndroidRelease?>(null) }
    var isCheckingUpdate by remember { mutableStateOf(false) }
    var updateStatusMessage by remember { mutableStateOf<String?>(null) }
    var updateStatusIsError by remember { mutableStateOf(false) }
    var isDownloadingUpdate by remember { mutableStateOf(false) }
    var downloadProgress by remember { mutableFloatStateOf(-1f) }
    var activeDownloadDetail by remember { mutableStateOf<VelaDownloadProgress?>(null) }
    var skippedDownloadSources by remember { mutableStateOf<Set<String>>(emptySet()) }
    var downloadJob by remember { mutableStateOf<Job?>(null) }
    var downloadedApk by remember { mutableStateOf<File?>(null) }
    var isExportingLogs by remember { mutableStateOf(false) }
    var logExportStatus by remember { mutableStateOf<String?>(null) }
    var logExportIsError by remember { mutableStateOf(false) }

    LaunchedEffect(isInitialLoadComplete) {
        if (!isInitialLoadComplete) return@LaunchedEffect
        val shouldCheck = withContext(Dispatchers.IO) {
            VelaAppPrefs.shouldRunBackgroundUpdateCheck(context)
        }
        if (shouldCheck) {
            val result = VelaUpdateChecker.checkForUpdate(
                channel = updateChannel,
                currentVersion = BuildConfig.VERSION_NAME,
                currentVersionCode = BuildConfig.VERSION_CODE
            )
            result.onSuccess { release ->
                withContext(Dispatchers.IO) {
                    VelaAppPrefs.saveLastUpdateCheckMs(context, System.currentTimeMillis())
                }
                availableRelease = release
            }
        }
    }

    fun checkUpdateManually(channel: VelaUpdateChannel) {
        if (isCheckingUpdate || isDownloadingUpdate) return
        isCheckingUpdate = true
        updateStatusMessage = null
        updateStatusIsError = false
        coroutineScope.launch {
            val result = VelaUpdateChecker.checkForUpdate(
                channel = channel,
                currentVersion = BuildConfig.VERSION_NAME,
                currentVersionCode = BuildConfig.VERSION_CODE
            )
            isCheckingUpdate = false
            result.onSuccess { release ->
                VelaAppPrefs.saveLastUpdateCheckMs(context, System.currentTimeMillis())
                if (availableRelease?.version != release?.version) {
                    downloadedApk = null
                }
                availableRelease = release
                if (release != null) {
                    updateStatusMessage = "发现新版本 v${release.version}"
                    updateStatusIsError = false
                } else {
                    updateStatusMessage = "已是最新版本 (v${BuildConfig.VERSION_NAME})"
                    updateStatusIsError = false
                }
            }.onFailure { err ->
                updateStatusMessage = "检查更新失败：${err.message ?: "网络异常"}"
                updateStatusIsError = true
            }
        }
    }

    fun downloadUpdate(release: VelaAndroidRelease, excludeSources: Set<String> = emptySet()) {
        downloadJob?.cancel()
        isDownloadingUpdate = true
        downloadProgress = -1f
        activeDownloadDetail = null
        skippedDownloadSources = excludeSources
        updateStatusMessage = if (excludeSources.isEmpty()) {
            "正在测速优选下载节点…"
        } else {
            "正在切换更快的下载节点…"
        }
        updateStatusIsError = false
        val job = coroutineScope.launch {
            try {
                val apkFile = VelaUpdateChecker.downloadAndVerifyApk(
                    context = context,
                    release = release,
                    excludeSources = excludeSources,
                    onProgressDetail = { detail ->
                        activeDownloadDetail = detail
                        downloadProgress = detail.fraction
                        updateStatusMessage = detail.formatStatusLine()
                    },
                    onProgress = { progress -> downloadProgress = progress }
                )
                downloadedApk = apkFile
                val doneSource = activeDownloadDetail?.sourceLabel?.takeIf { it.isNotBlank() }
                updateStatusMessage = if (doneSource != null) {
                    "校验通过（$doneSource），点击安装更新"
                } else {
                    "校验通过，点击安装更新"
                }
                updateStatusIsError = false
                isDownloadingUpdate = false
            } catch (ce: CancellationException) {
                throw ce
            } catch (t: Throwable) {
                downloadedApk = null
                updateStatusMessage = t.message ?: "下载或校验失败"
                updateStatusIsError = true
                isDownloadingUpdate = false
            }
        }
        downloadJob = job
    }

    fun switchDownloadSource(release: VelaAndroidRelease) {
        val currentId = activeDownloadDetail?.sourceId?.takeIf { it.isNotBlank() }
        val nextExcluded = if (currentId != null) {
            skippedDownloadSources + currentId
        } else {
            skippedDownloadSources
        }
        downloadUpdate(release, excludeSources = nextExcluded)
    }

    fun installDownloadedApk(apkFile: File) {
        if (!apkFile.isFile) {
            downloadedApk = null
            updateStatusMessage = "安装包已过期，请重新下载"
            updateStatusIsError = true
            return
        }
        if (!VelaUpdateChecker.canRequestPackageInstalls(context)) {
            updateStatusMessage = "请在系统设置中允许 Vela 安装应用后返回重试"
            updateStatusIsError = false
            try {
                context.startActivity(VelaUpdateChecker.buildUnknownSourcesSettingsIntent(context))
            } catch (_: Throwable) {
            }
            return
        }
        try {
            context.startActivity(VelaUpdateChecker.buildInstallIntent(context, apkFile))
        } catch (t: Throwable) {
            updateStatusMessage = "无法拉起系统安装器：${t.message.orEmpty()}"
            updateStatusIsError = true
        }
    }

    var showConfigSheet by remember { mutableStateOf(false) }
    var showSettingsSheet by remember { mutableStateOf(false) }
    var showQrScanner by remember { mutableStateOf(false) }
    val hardwareProfile = remember(context) { VelaDeviceFormFactor.resolve(context) }
    val isTvMode = hardwareProfile.isTv
    val supportsCameraQr = hardwareProfile.supportsCameraQrPairing
    val hasTouchscreen = hardwareProfile.hasTouchscreen
    var cameraFreePairingHost by remember { mutableStateOf<DiscoveredVelaHost?>(null) }
    val heroPrimaryFocusRequester = remember { FocusRequester() }
    var sheetFeedback by remember { mutableStateOf<Pair<String, Boolean>?>(null) }

    fun openAddHostSheet(expandManualForm: Boolean = false) {
        editingHostId = null
        formName = ""
        formLanIp = ""
        formRemoteIp = ""
        formPort = "47890"
        formFingerprint = ""
        formP2pEndpointId = ""
        formHostOs = ""
        sheetFeedback = null
        showManualHostForm = expandManualForm
        showConfigSheet = true
    }

    fun openPairingEntryForHost(target: SavedVelaHost? = null) {
        if (supportsCameraQr) {
            showQrScanner = true
            return
        }
        val matchedDiscovered = target?.let { host ->
            discoveredHosts.firstOrNull { disc ->
                (host.fingerprint.isNotBlank() && disc.matchesSavedFingerprint(host.fingerprint)) ||
                    (host.lanIp.isNotBlank() && disc.lanIp == host.lanIp)
            }
        }
        if (matchedDiscovered != null) {
            cameraFreePairingHost = matchedDiscovered
        } else {
            openAddHostSheet(expandManualForm = false)
        }
    }

    LaunchedEffect(openQrRequestNonce) {
        if (openQrRequestNonce > 0) {
            openPairingEntryForHost()
        }
    }

    val inputModeManager = LocalInputModeManager.current
    LaunchedEffect(isTvMode, isInitialLoadComplete, savedHosts.isEmpty(), unpairedDiscoveredHosts.isNotEmpty()) {
        if (isTvMode && isInitialLoadComplete && !showConfigSheet && !showSettingsSheet && cameraFreePairingHost == null) {
            withFrameNanos { }
            requestTvKeyboardInputMode(inputModeManager)
            runCatching { heroPrimaryFocusRequester.requestFocus() }
        }
    }

    fun openEditHostSheet(host: SavedVelaHost) {
        editingHostId = host.id
        formName = host.name
        formLanIp = host.lanIp
        formRemoteIp = host.remoteIp
        formPort = host.port.toString()
        formFingerprint = host.fingerprint
        formP2pEndpointId = host.p2pEndpointId
        formHostOs = host.hostOs
        sheetFeedback = null
        showManualHostForm = true
        showConfigSheet = true
    }

    val vaultHostKey = remember(formFingerprint, formLanIp, formRemoteIp, formName) {
        VelaCredentialVault.resolveHostKey(formFingerprint, formLanIp, formRemoteIp, formName)
    }
    var hasSavedBiometric by remember { mutableStateOf(false) }
    LaunchedEffect(showConfigSheet, vaultHostKey) {
        if (showConfigSheet) {
            hasSavedBiometric = withContext(Dispatchers.IO) {
                VelaCredentialVault.hasSavedCredential(context, vaultHostKey)
            }
        }
    }

    fun applyPairingPayload(payload: VelaPairingPayload, autoConnect: Boolean) {
        val resolvedName = payload.name.ifBlank { "My Computer" }
        coroutineScope.launch {
            val (updated, saved) = withContext(Dispatchers.IO) {
                VelaHostStore.upsertHost(
                    context = context,
                    explicitHostId = null, // Deduplicates by fingerprint/P2P ID -> never overwrites a different computer!
                    name = resolvedName,
                    lanIp = payload.lanIp,
                    remoteIp = payload.tailscaleIp,
                    port = payload.port,
                    fingerprint = payload.fingerprint,
                    p2pEndpointId = payload.p2pEndpointId,
                    hostOs = payload.hostOs,
                    // Never mark connected before verified session handshake; SessionActivity updates
                    // `lastConnectedMs` only after HelloAck so failed attempts never pollute MRU order.
                    markConnectedNow = false,
                    pairingToken = payload.pairingToken.takeIf { it.isNotBlank() },
                    ipv6Ip = payload.ipv6Ip.takeIf { it.isNotBlank() }
                )
            }
            hostSnapshot = updated
            userManuallySelectedHost = true
            manualSelectedHostId = saved.id
            editingHostId = saved.id
            formName = saved.name
            formLanIp = saved.lanIp
            formRemoteIp = saved.remoteIp
            formPort = saved.port.toString()
            formFingerprint = saved.fingerprint
            formP2pEndpointId = saved.p2pEndpointId
            formHostOs = saved.hostOs
            if (autoConnect) {
                showQrScanner = false
                showConfigSheet = false
                connectSavedHost(saved)
            }
        }
    }

    fun pastePairingFromClipboard(autoConnect: Boolean = false): Boolean {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val raw = cm?.primaryClip
            ?.takeIf { it.itemCount > 0 }
            ?.getItemAt(0)
            ?.coerceToText(context)
            ?.toString()
            .orEmpty()
        val parsed = VelaPairingPayload.parse(raw)
        return if (parsed != null) {
            applyPairingPayload(parsed, autoConnect = autoConnect)
            sheetFeedback = if (autoConnect) {
                "已解析配对信息，正在连接…"
            } else {
                "已导入配对信息到电脑列表"
            } to false
            true
        } else {
            sheetFeedback = "剪贴板中未找到有效的配对信息" to true
            false
        }
    }

    val heroCardModel = remember(selectedHost, discoveredHosts, previewBitmap) {
        selectedHost?.let {
            HomeHostHierarchy.resolveHostCard(
                host = it,
                discoveredHosts = discoveredHosts,
                hasCachedPreview = previewBitmap != null
            )
        }
    }
    val remainingCardModels = remember(remainingSavedHosts, discoveredHosts) {
        remainingSavedHosts.map {
            HomeHostHierarchy.resolveHostCard(
                host = it,
                discoveredHosts = discoveredHosts,
                hasCachedPreview = false
            )
        }
    }

    val activeLan = selectedHost?.lanIp.orEmpty()
    val activeRemote = selectedHost?.remoteIp.orEmpty()
    val activeP2p = selectedHost?.p2pEndpointId.orEmpty()
    val networkLabel = remember(activeLan, activeRemote, activeP2p) {
        when {
            activeLan.isNotBlank() && activeRemote.isNotBlank() && activeP2p.isNotBlank() -> "局域网 · 远程 · P2P"
            activeLan.isNotBlank() && activeRemote.isNotBlank() -> "局域网 · 远程"
            activeLan.isNotBlank() && activeP2p.isNotBlank() -> "局域网 · P2P"
            activeLan.isNotBlank() -> "局域网 · $activeLan"
            activeRemote.isNotBlank() && activeP2p.isNotBlank() -> "远程 · P2P"
            activeRemote.isNotBlank() -> "远程 · $activeRemote"
            activeP2p.isNotBlank() -> "P2P · ${activeP2p.take(10)}…"
            else -> if (supportsCameraQr) "扫码或点击右上角 + 添加电脑" else "选择局域网电脑或点击右上角 + 添加"
        }
    }

    val onPrimaryAction: () -> Unit = {
        val model = heroCardModel
        val target = selectedHost
        when {
            target == null || model == null -> openPairingEntryForHost()
            model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN -> {
                VelaHaptics.tick(hostView)
                openPairingEntryForHost(target)
            }
            target.hasAnyEndpoint -> {
                VelaHaptics.confirm(hostView)
                connectSavedHost(target)
            }
            else -> openPairingEntryForHost(target)
        }
    }

    val onSelectSavedHost: (SavedVelaHost) -> Unit = { host ->
        VelaHaptics.tick(hostView)
        userManuallySelectedHost = true
        manualSelectedHostId = host.id
        coroutineScope.launch {
            val updated = withContext(Dispatchers.IO) {
                VelaHostStore.selectHost(context, host.id)
            }
            hostSnapshot = updated
        }
    }

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .background(palette.canvas)
            .statusBarsPadding()
            .navigationBarsPadding(),
        contentAlignment = Alignment.TopCenter
    ) {
        // Balanced 2-pane hero on Tablets, Unfolded Foldables, and Android TV.
        val isTwoPaneLandscape = isTvMode || (maxWidth >= 600.dp && maxHeight < maxWidth * 1.15f)
        val containerMaxWidth = if (isTvMode) 1120.dp else if (isTwoPaneLandscape) 980.dp else 540.dp
        val horizontalPadding = if (isTvMode) VelaTvMetrics.OVERSCAN_HORIZONTAL else 20.dp
        val verticalPadding = if (isTvMode) VelaTvMetrics.OVERSCAN_VERTICAL else 12.dp

        Column(
            modifier = Modifier
                .fillMaxSize()
                .widthIn(max = containerMaxWidth)
                .padding(horizontal = horizontalPadding, vertical = verticalPadding)
        ) {
            // Top minimal circular icon buttons: Settings (left) + single unified Add Computer `+` (right)
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                CircularIconButton(
                    icon = VelaIcons.Settings,
                    contentDescription = "设置",
                    showBadgeDot = availableRelease != null,
                    onClick = { showSettingsSheet = true }
                )
                CircularIconButton(
                    icon = VelaIcons.Plus,
                    contentDescription = "添加电脑",
                    onClick = { openAddHostSheet() }
                )
            }

            if (homeTopActiveBannerSlot != null) {
                Spacer(Modifier.height(10.dp))
                homeTopActiveBannerSlot()
            }

            Spacer(Modifier.height(if (isTwoPaneLandscape) 14.dp else 18.dp))

            // Brand mark + large bold header
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                VelaBrandMark(size = 34.dp)
                Text(
                    text = "电脑",
                    fontSize = 34.sp,
                    fontWeight = FontWeight.Bold,
                    color = palette.inkPrimary,
                    letterSpacing = (-0.5).sp
                )
            }

            Spacer(Modifier.height(if (isTwoPaneLandscape) 12.dp else 14.dp))

            if (!isInitialLoadComplete) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                    contentAlignment = Alignment.Center
                ) {
                    CircularProgressIndicator(
                        color = palette.accentPrimary,
                        strokeWidth = 2.dp,
                        modifier = Modifier.size(22.dp)
                    )
                }
            } else if (savedHosts.isEmpty()) {
                // First-30-Seconds Onboarding Hero: QR scan on camera devices;
                // mDNS LAN discovery + camera-free pairing front-and-center on TV / camera-less devices.
                FirstRunOnboardingHero(
                    isTwoPaneLandscape = isTwoPaneLandscape,
                    isTvMode = isTvMode,
                    supportsCameraQr = supportsCameraQr,
                    discoveredHosts = unpairedDiscoveredHosts,
                    primaryFocusRequester = if (isTvMode) heroPrimaryFocusRequester else null,
                    onScanQrClick = {
                        VelaHaptics.tick(hostView)
                        openPairingEntryForHost()
                    },
                    onPastePairingClick = {
                        VelaHaptics.tick(hostView)
                        if (!pastePairingFromClipboard(autoConnect = true)) {
                            openAddHostSheet(expandManualForm = false)
                        }
                    },
                    onManualAddClick = {
                        VelaHaptics.tick(hostView)
                        openAddHostSheet(expandManualForm = true)
                    },
                    onSelectDiscoveredHost = { discovered ->
                        VelaHaptics.tick(hostView)
                        if (supportsCameraQr) {
                            showQrScanner = true
                        } else {
                            cameraFreePairingHost = discovered
                        }
                    },
                    secondarySlot = homeSecondarySlot,
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f)
                )
            } else if (isTwoPaneLandscape) {
                val activeModel = heroCardModel!!
                // 2-pane landscape hero for Tablet & Unfolded Foldable
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                    horizontalArrangement = Arrangement.spacedBy(28.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    HostPreviewCard(
                        previewBitmap = previewBitmap,
                        previewBadgeLabel = activeModel.previewBadgeLabel,
                        onClick = onPrimaryAction,
                        modifier = Modifier
                            .weight(0.54f)
                            .fillMaxHeight(0.84f)
                            .heightIn(min = 240.dp, max = 440.dp)
                    )
                    Column(
                        modifier = Modifier
                            .weight(0.46f)
                            .verticalScroll(rememberScrollState()),
                        verticalArrangement = Arrangement.spacedBy(16.dp),
                        horizontalAlignment = Alignment.Start
                    ) {
                        HostIdentityBlock(
                            model = activeModel,
                            networkLabel = networkLabel,
                            alignment = Alignment.Start
                        )
                        HostPrimaryActionsRow(
                            model = activeModel,
                            supportsCameraQr = supportsCameraQr,
                            primaryFocusRequester = if (isTvMode) heroPrimaryFocusRequester else null,
                            onPrimaryClick = onPrimaryAction,
                            onConfigClick = {
                                selectedHost?.let(::openEditHostSheet) ?: openAddHostSheet()
                            }
                        )
                        if (remainingCardModels.isNotEmpty()) {
                            RemainingSavedHostsSection(
                                hosts = remainingCardModels,
                                onSelectHost = onSelectSavedHost,
                                onQuickConnectHost = { model ->
                                    if (model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN) {
                                        openPairingEntryForHost(model.host)
                                    } else {
                                        VelaHaptics.confirm(hostView)
                                        connectSavedHost(model.host)
                                    }
                                },
                                onAddClick = { openAddHostSheet() }
                            )
                        }
                        if (unpairedDiscoveredHosts.isNotEmpty()) {
                            DiscoveredHostsSection(
                                hosts = unpairedDiscoveredHosts,
                                title = if (supportsCameraQr) {
                                    "局域网发现的新电脑 · 需要扫码配对"
                                } else {
                                    "附近局域网电脑 · 点击输入验证码配对"
                                },
                                showRequiresPairBadge = true,
                                pairBadgeLabel = if (supportsCameraQr) {
                                    HomeHostHierarchy.DISCOVERED_REQUIRES_QR_LABEL
                                } else {
                                    "输入验证码配对"
                                },
                                onSelectHost = { discovered ->
                                    VelaHaptics.tick(hostView)
                                    if (supportsCameraQr) {
                                        showQrScanner = true
                                    } else {
                                        cameraFreePairingHost = discovered
                                    }
                                }
                            )
                        }
                        homeSecondarySlot?.invoke()
                    }
                }
            } else {
                val activeModel = heroCardModel!!
                // Scrollable single-column returning-user home hierarchy for Phone & Portrait Tablet:
                // 1. Prominent 1-Tap Resume Hero Card ("继续到 <Host> · <上次屏幕>")
                // 2. Remaining Saved Hosts sorted by Most Recently Used
                // 3. Unpaired mDNS LAN devices explicitly marked "需要扫码配对"
                // 4. Optional generic secondary slot (e.g. auxiliary companion tools)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f)
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(16.dp)
                ) {
                    HostPreviewCard(
                        previewBitmap = previewBitmap,
                        previewBadgeLabel = activeModel.previewBadgeLabel,
                        onClick = onPrimaryAction,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 210.dp, max = 300.dp)
                    )

                    HostIdentityBlock(
                        model = activeModel,
                        networkLabel = networkLabel,
                        alignment = Alignment.CenterHorizontally,
                        modifier = Modifier.fillMaxWidth()
                    )

                    HostPrimaryActionsRow(
                        model = activeModel,
                        supportsCameraQr = supportsCameraQr,
                        primaryFocusRequester = if (isTvMode) heroPrimaryFocusRequester else null,
                        onPrimaryClick = onPrimaryAction,
                        onConfigClick = {
                            selectedHost?.let(::openEditHostSheet) ?: openAddHostSheet()
                        }
                    )

                    if (remainingCardModels.isNotEmpty()) {
                        RemainingSavedHostsSection(
                            hosts = remainingCardModels,
                            onSelectHost = onSelectSavedHost,
                            onQuickConnectHost = { model ->
                                if (model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN) {
                                    openPairingEntryForHost(model.host)
                                } else {
                                    VelaHaptics.confirm(hostView)
                                    connectSavedHost(model.host)
                                }
                            },
                            onAddClick = { openAddHostSheet() }
                        )
                    }

                    if (unpairedDiscoveredHosts.isNotEmpty()) {
                        DiscoveredHostsSection(
                            hosts = unpairedDiscoveredHosts,
                            title = if (supportsCameraQr) {
                                "局域网发现的新电脑 · 需要扫码配对"
                            } else {
                                "附近局域网电脑 · 点击输入验证码配对"
                            },
                            showRequiresPairBadge = true,
                            pairBadgeLabel = if (supportsCameraQr) {
                                HomeHostHierarchy.DISCOVERED_REQUIRES_QR_LABEL
                            } else {
                                "输入验证码配对"
                            },
                            onSelectHost = { discovered ->
                                VelaHaptics.tick(hostView)
                                if (supportsCameraQr) {
                                    showQrScanner = true
                                } else {
                                    cameraFreePairingHost = discovered
                                }
                            }
                        )
                    }

                    homeSecondarySlot?.invoke()

                    Spacer(Modifier.height(8.dp))
                }
            }
        }
    }

    // Progressive-Disclosure Host Config Bottom Sheet
    if (showConfigSheet) {
        val configSheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        ModalBottomSheet(
            onDismissRequest = { showConfigSheet = false },
            sheetState = configSheetState,
            containerColor = palette.card,
            contentColor = palette.inkPrimary,
            dragHandle = { BottomSheetDefaults.DragHandle(color = palette.borderStrong) }
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .navigationBarsPadding()
                    .imePadding()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 20.dp)
                    .padding(bottom = 36.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                Text(
                    text = if (editingHostId != null) "编辑电脑配置" else "添加新电脑",
                    fontSize = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = palette.inkPrimary
                )
                Text(
                    text = "支持同时配对多台 Mac 与 Windows，扫码或导入配对信息会自动新增并保留已有电脑。",
                    fontSize = 13.sp,
                    color = palette.inkSecondary
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    if (supportsCameraQr) {
                        Surface(
                            color = palette.well,
                            shape = RoundedCornerShape(14.dp),
                            border = BorderStroke(1.dp, palette.borderStrong),
                            modifier = Modifier
                                .weight(1f)
                                .height(48.dp)
                                .clip(RoundedCornerShape(14.dp))
                                .velaTvFocusable(shape = RoundedCornerShape(14.dp))
                                .clickable {
                                    showConfigSheet = false
                                    showQrScanner = true
                                }
                        ) {
                            Row(
                                modifier = Modifier.fillMaxSize(),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Icon(
                                    imageVector = VelaIcons.QrCode,
                                    contentDescription = null,
                                    tint = palette.accentPrimary,
                                    modifier = Modifier.size(18.dp)
                                )
                                Spacer(Modifier.width(6.dp))
                                Text(
                                    text = "扫码配对",
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = palette.inkPrimary
                                )
                            }
                        }
                    }

                    Surface(
                        color = palette.well,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, palette.borderStrong),
                        modifier = Modifier
                            .weight(1f)
                            .height(48.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .velaTvFocusable(shape = RoundedCornerShape(14.dp))
                            .clickable { pastePairingFromClipboard(autoConnect = false) }
                    ) {
                        Row(
                            modifier = Modifier.fillMaxSize(),
                            horizontalArrangement = Arrangement.Center,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Icon(
                                imageVector = VelaIcons.Clipboard,
                                contentDescription = null,
                                tint = palette.inkPrimary,
                                modifier = Modifier.size(17.dp)
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = "粘贴配对信息",
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                        }
                    }
                }

                sheetFeedback?.let { (message, isError) ->
                    Text(
                        text = message,
                        fontSize = 12.sp,
                        color = if (isError) palette.danger else palette.success
                    )
                }

                if (discoveredHosts.isNotEmpty()) {
                    val manualEditing = editingHostId != null || showManualHostForm
                    DiscoveredHostsSection(
                        hosts = discoveredHosts,
                        title = when {
                            manualEditing -> "局域网发现的电脑（点击填入地址 · 首次仍需配对）"
                            supportsCameraQr -> "局域网发现的电脑 · 需要扫码配对"
                            else -> "附近局域网电脑 · 点击输入验证码配对"
                        },
                        showRequiresPairBadge = !manualEditing,
                        pairBadgeLabel = if (supportsCameraQr) {
                            HomeHostHierarchy.DISCOVERED_REQUIRES_QR_LABEL
                        } else {
                            "输入验证码配对"
                        },
                        onSelectHost = { host ->
                            if (!manualEditing) {
                                VelaHaptics.tick(hostView)
                                showConfigSheet = false
                                if (supportsCameraQr) {
                                    showQrScanner = true
                                } else {
                                    cameraFreePairingHost = host
                                }
                            } else {
                                formName = host.hostName.ifBlank { formName.ifBlank { "My Computer" } }
                                formLanIp = host.lanIp
                                formRemoteIp = host.tailscaleIp
                                formPort = host.port.toString()
                                formHostOs = host.hostOs
                                if (host.fullFingerprint.isNotBlank()) {
                                    formFingerprint = host.fullFingerprint
                                }
                                sheetFeedback = "已填入 ${host.hostName} 局域网地址（未配对设备请先完成配对）" to false
                            }
                        }
                    )
                }

                // Progressive disclosure: tuck the 6-field manual form behind an expandable toggle when adding a new host
                if (editingHostId == null) {
                    Surface(
                        color = palette.well,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, palette.borderSubtle),
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(14.dp))
                            .velaTvFocusable(shape = RoundedCornerShape(14.dp))
                            .clickable { showManualHostForm = !showManualHostForm }
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 14.dp, vertical = 12.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Text(
                                text = "手动填写 IP / 端口与高级参数",
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                            Icon(
                                imageVector = if (showManualHostForm) VelaIcons.ChevronDown else VelaIcons.ChevronRight,
                                contentDescription = if (showManualHostForm) "收起手动配置" else "展开手动配置",
                                tint = palette.inkSecondary,
                                modifier = Modifier.size(18.dp)
                            )
                        }
                    }
                }

                AnimatedVisibility(visible = editingHostId != null || showManualHostForm) {
                    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        VelaSheetField(
                            value = formName,
                            onValueChange = { formName = it },
                            label = "电脑名称",
                            placeholder = "例如 MacBook Pro 或 Windows PC"
                        )
                        VelaSheetField(
                            value = formLanIp,
                            onValueChange = { formLanIp = it },
                            label = "局域网 IP",
                            placeholder = "例如 192.168.1.100"
                        )
                        VelaSheetField(
                            value = formRemoteIp,
                            onValueChange = { formRemoteIp = it },
                            label = "远程 / Tailscale IP",
                            placeholder = "例如 100.64.x.x"
                        )
                        VelaSheetField(
                            value = formPort,
                            onValueChange = { formPort = it },
                            label = "端口",
                            placeholder = "47890"
                        )
                        VelaSheetField(
                            value = formFingerprint,
                            onValueChange = { formFingerprint = it },
                            label = "安全指纹（首次留空自动绑定）",
                            placeholder = "64 位十六进制指纹"
                        )
                        VelaSheetField(
                            value = formP2pEndpointId,
                            onValueChange = { formP2pEndpointId = it },
                            label = "P2P 节点 ID（可选，扫码自动填入）",
                            placeholder = "用于无公网 IP 时的 P2P 打洞兜底"
                        )
                    }
                }

                if (formFingerprint.isNotBlank() || hasSavedBiometric || editingHostId != null) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        if (formFingerprint.isNotBlank()) {
                            TextButton(
                                onClick = { formFingerprint = "" },
                                contentPadding = PaddingValues(horizontal = 4.dp, vertical = 0.dp)
                            ) {
                                Text("清除指纹", color = palette.danger, fontSize = 13.sp)
                            }
                        }
                        if (hasSavedBiometric) {
                            TextButton(
                                onClick = {
                                    val persistedHost = editingHostId?.let { id ->
                                        hostSnapshot.hosts.firstOrNull { it.id == id }
                                    }
                                    for (key in resolveVaultKeysForHostDeletion(persistedHost, vaultHostKey)) {
                                        VelaCredentialVault.clearCredential(context, key)
                                    }
                                    hasSavedBiometric = false
                                    sheetFeedback = "已清除已保存的解锁密码" to false
                                },
                                contentPadding = PaddingValues(horizontal = 4.dp, vertical = 0.dp)
                            ) {
                                Text("清除解锁密码", color = palette.danger, fontSize = 13.sp)
                            }
                        }
                        editingHostId?.let { idToDelete ->
                            TextButton(
                                onClick = {
                                    val persistedHost = hostSnapshot.hosts.firstOrNull { it.id == idToDelete }
                                    val vaultKeysToClear = resolveVaultKeysForHostDeletion(persistedHost, vaultHostKey)
                                    coroutineScope.launch {
                                        val updated = withContext(Dispatchers.IO) {
                                            for (key in vaultKeysToClear) {
                                                VelaCredentialVault.clearCredential(context, key)
                                            }
                                            VelaHostStore.deleteHost(context, idToDelete)
                                        }
                                        hostSnapshot = updated
                                        userManuallySelectedHost = false
                                        manualSelectedHostId = updated.selectedHostId
                                        showConfigSheet = false
                                    }
                                },
                                contentPadding = PaddingValues(horizontal = 4.dp, vertical = 0.dp)
                            ) {
                                Text("删除此电脑", color = palette.danger, fontSize = 13.sp)
                            }
                        }
                    }
                }

                Spacer(Modifier.height(4.dp))

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    OutlinedButton(
                        onClick = {
                            if (formLanIp.isNotBlank() || formRemoteIp.isNotBlank() || formP2pEndpointId.isNotBlank()) {
                                val targetEditId = editingHostId
                                val nameVal = formName
                                val lanVal = formLanIp
                                val remoteVal = formRemoteIp
                                val portVal = formPort.trim().toIntOrNull() ?: 47890
                                val fpVal = formFingerprint
                                val p2pVal = formP2pEndpointId
                                val osVal = formHostOs
                                coroutineScope.launch {
                                    val (updated, saved) = withContext(Dispatchers.IO) {
                                        VelaHostStore.upsertHost(
                                            context = context,
                                            explicitHostId = targetEditId,
                                            name = nameVal,
                                            lanIp = lanVal,
                                            remoteIp = remoteVal,
                                            port = portVal,
                                            fingerprint = fpVal,
                                            p2pEndpointId = p2pVal,
                                            hostOs = osVal,
                                            markConnectedNow = false
                                        )
                                    }
                                    hostSnapshot = updated
                                    userManuallySelectedHost = true
                                    manualSelectedHostId = saved.id
                                    showConfigSheet = false
                                }
                            } else {
                                sheetFeedback = "请至少填写局域网 IP、远程 IP 或 P2P 节点 ID" to true
                            }
                        },
                        shape = RoundedCornerShape(24.dp),
                        border = BorderStroke(1.dp, palette.borderStrong),
                        modifier = Modifier
                            .weight(1f)
                            .height(48.dp)
                            .velaTvFocusable(shape = RoundedCornerShape(24.dp))
                    ) {
                        Text("仅保存", color = palette.inkPrimary)
                    }
                    Button(
                        onClick = {
                            if (formLanIp.isNotBlank() || formRemoteIp.isNotBlank() || formP2pEndpointId.isNotBlank()) {
                                val targetEditId = editingHostId
                                val nameVal = formName
                                val lanVal = formLanIp
                                val remoteVal = formRemoteIp
                                val portVal = formPort.trim().toIntOrNull() ?: 47890
                                val fpVal = formFingerprint
                                val p2pVal = formP2pEndpointId
                                val osVal = formHostOs
                                coroutineScope.launch {
                                    val (updated, saved) = withContext(Dispatchers.IO) {
                                        VelaHostStore.upsertHost(
                                            context = context,
                                            explicitHostId = targetEditId,
                                            name = nameVal,
                                            lanIp = lanVal,
                                            remoteIp = remoteVal,
                                            port = portVal,
                                            fingerprint = fpVal,
                                            p2pEndpointId = p2pVal,
                                            hostOs = osVal,
                                            // Do NOT pollute MRU order before verified session handshake.
                                            markConnectedNow = false
                                        )
                                    }
                                    hostSnapshot = updated
                                    userManuallySelectedHost = false
                                    manualSelectedHostId = saved.id
                                    showConfigSheet = false
                                    connectSavedHost(saved)
                                }
                            } else {
                                sheetFeedback = "请至少填写局域网 IP、远程 IP 或 P2P 节点 ID" to true
                            }
                        },
                        colors = ButtonDefaults.buttonColors(containerColor = palette.ctaBg),
                        shape = RoundedCornerShape(24.dp),
                        modifier = Modifier
                            .weight(1.3f)
                            .height(48.dp)
                            .velaTvFocusable(shape = RoundedCornerShape(24.dp))
                    ) {
                        Text("保存并连接", fontWeight = FontWeight.SemiBold, color = palette.ctaInk)
                    }
                }
            }
        }
    }

    // Real, Ultra-Clean Settings Sheet
    if (showSettingsSheet) {
        val settingsSheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        val switchColors = SwitchDefaults.colors(
            checkedThumbColor = palette.ctaInk,
            checkedTrackColor = palette.ctaBg,
            uncheckedThumbColor = palette.inkSecondary,
            uncheckedTrackColor = palette.well,
            uncheckedBorderColor = palette.borderStrong
        )
        ModalBottomSheet(
            onDismissRequest = { showSettingsSheet = false },
            sheetState = settingsSheetState,
            containerColor = palette.card,
            contentColor = palette.inkPrimary,
            dragHandle = { BottomSheetDefaults.DragHandle(color = palette.borderStrong) }
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .navigationBarsPadding()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 20.dp)
                    .padding(bottom = 36.dp),
                verticalArrangement = Arrangement.spacedBy(18.dp)
            ) {
                Text(
                    text = "设置",
                    fontSize = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = palette.inkPrimary
                )

                // 1. 副屏字号 — 3-pill segmented selector
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = "副屏字号",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        color = palette.inkSecondary
                    )
                    SegmentedPillSelector(
                        options = DisplayZoomPreset.entries,
                        selected = zoomPreset,
                        labelOf = { it.label },
                        onSelect = { preset ->
                            zoomPreset = preset
                            VelaAppPrefs.saveDisplayZoomPreset(context, preset)
                        }
                    )
                }

                // Touch-only pointer & touchpad gesture controls are hidden on non-touch TV devices.
                if (hasTouchscreen) {
                    // 2. 默认操控 — 2-pill selector
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(
                            text = "默认操控",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = palette.inkSecondary
                        )
                        SegmentedPillSelector(
                            options = listOf(false, true),
                            selected = defaultDirectTouch,
                            labelOf = { if (it) "直触" else "触控板" },
                            onSelect = { direct ->
                                defaultDirectTouch = direct
                                VelaAppPrefs.saveDefaultDirectTouch(context, direct)
                            }
                        )
                    }

                    // 2b. 触控板手势预设 — 3-pill selector
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(
                            text = "触控板手势预设",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = palette.inkSecondary
                        )
                        SegmentedPillSelector(
                            options = GesturePreset.entries,
                            selected = touchpadConfig.preset,
                            labelOf = { gesturePresetShortLabel(it) },
                            onSelect = { preset ->
                                val updated = touchpadConfig.copy(preset = preset)
                                touchpadConfig = updated
                                VelaAppPrefs.saveTouchpadTuningConfig(context, updated)
                            }
                        )
                        Text(
                            text = gesturePresetSubtitle(touchpadConfig.preset),
                            fontSize = 12.sp,
                            color = palette.inkSecondary
                        )
                    }

                    // 3. 点击输入框自动弹键盘 — Material 3 Switch
                    Surface(
                        color = palette.well,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, palette.borderSubtle),
                        modifier = Modifier.fillMaxWidth()
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 16.dp, vertical = 10.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Text(
                                text = "点击输入框自动弹键盘",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                            Switch(
                                checked = autoShowKeyboard,
                                onCheckedChange = { enabled ->
                                    autoShowKeyboard = enabled
                                    VelaAppPrefs.saveAutoShowKeyboard(context, enabled)
                                },
                                colors = switchColors
                            )
                        }
                    }
                }

                // 4. 远程音频（默认开启）— Material 3 Switch
                Surface(
                    color = palette.well,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, palette.borderSubtle),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            Text(
                                text = "远程音频（默认开启）",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                            Text(
                                text = "会话中手机音量键可直接调节远程播放音量",
                                fontSize = 12.sp,
                                color = palette.inkSecondary
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Switch(
                            checked = remoteAudioEnabled,
                            onCheckedChange = { enabled ->
                                remoteAudioEnabled = enabled
                                VelaAppPrefs.setRemoteAudioEnabled(context, enabled)
                            },
                            colors = switchColors
                        )
                    }
                }

                // 5. 双向剪贴板同步 — Material 3 Switch
                Surface(
                    color = palette.well,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, palette.borderSubtle),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            Text(
                                text = "双向剪贴板同步",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                            Text(
                                text = "仅在会话连接期间自动同步文本与图片",
                                fontSize = 12.sp,
                                color = palette.inkSecondary
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Switch(
                            checked = clipboardSyncEnabled,
                            onCheckedChange = { enabled ->
                                clipboardSyncEnabled = enabled
                                VelaAppPrefs.setClipboardSyncEnabled(context, enabled)
                            },
                            colors = switchColors
                        )
                    }
                }

                // 5b. 外接键盘 Ctrl <-> ⌘ 互换 (macOS)
                Surface(
                    color = palette.well,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, palette.borderSubtle),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            Text(
                                text = "外接键盘 Ctrl ↔ ⌘ 互换",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                            Text(
                                text = "连接 Mac 时将外接键盘 Ctrl 映射为 Command (⌘)",
                                fontSize = 12.sp,
                                color = palette.inkSecondary
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Switch(
                            checked = swapCtrlCmdEnabled,
                            onCheckedChange = { enabled ->
                                swapCtrlCmdEnabled = enabled
                                VelaAppPrefs.setSwapCtrlCmdEnabled(context, enabled)
                            },
                            colors = switchColors
                        )
                    }
                }

                // 5c. 自动接收电脑发来的文件（默认关闭，需逐次确认）
                Surface(
                    color = palette.well,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, palette.borderSubtle),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            Text(
                                text = "自动接收电脑发来的文件",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                            Text(
                                text = "关闭时每次接收文件前弹出确认（单文件上限 512MB）",
                                fontSize = 12.sp,
                                color = palette.inkSecondary
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Switch(
                            checked = autoAcceptFilesEnabled,
                            onCheckedChange = { enabled ->
                                autoAcceptFilesEnabled = enabled
                                VelaAppPrefs.setAutoAcceptFilesEnabled(context, enabled)
                            },
                            colors = switchColors
                        )
                    }
                }

                // 5d. 后台保活（通知与电池无限制）
                val keepaliveDot = if (keepaliveHealth.isOptimal) palette.success else palette.warning
                Surface(
                    color = palette.well,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(
                        1.dp,
                        if (keepaliveHealth.isOptimal) palette.borderSubtle else palette.warning.copy(alpha = 0.42f)
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(16.dp))
                        .clickable {
                            val targetIntent = if (!keepaliveHealth.notificationsGranted) {
                                VelaSessionService.buildNotificationSettingsIntent(context)
                            } else {
                                VelaSessionService.buildBatteryOptimizationIntent(context)
                            }
                            runCatching { context.startActivity(targetIntent) }
                        }
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Box(
                            modifier = Modifier
                                .size(9.dp)
                                .background(keepaliveDot, CircleShape)
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            Text(
                                text = "后台保活（通知与电池无限制）",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                            Text(
                                text = keepaliveHealth.summaryLabel,
                                fontSize = 12.sp,
                                color = if (keepaliveHealth.isOptimal) palette.inkSecondary else palette.warning
                            )
                        }
                        if (!keepaliveHealth.isOptimal) {
                            Surface(
                                color = palette.accentSoft,
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, palette.accentPrimary.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = if (!keepaliveHealth.notificationsGranted) "开启通知" else "去设置",
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = palette.accentPrimary,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                                )
                            }
                        } else {
                            Icon(
                                imageVector = VelaIcons.ChevronRight,
                                contentDescription = "打开电池优化设置",
                                tint = palette.inkSecondary,
                                modifier = Modifier.size(18.dp)
                            )
                        }
                    }
                }

                // 6. Collapsible 网络与 P2P 打洞（高级）
                Surface(
                    color = palette.well,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, palette.borderSubtle),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column(modifier = Modifier.fillMaxWidth()) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable { showAdvancedNetwork = !showAdvancedNetwork }
                                .padding(horizontal = 16.dp, vertical = 14.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(2.dp)
                            ) {
                                Text(
                                    text = "网络与 P2P 打洞（高级）",
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = palette.inkPrimary
                                )
                                Text(
                                    text = if (usbTransportMode == UsbTransportMode.USB_ONLY) {
                                        "仅 USB 有线（ADB）· 不走 Wi-Fi / P2P"
                                    } else {
                                        val wirelessSummary = if (p2pEnabled) {
                                            if (customRelayUrl.isBlank()) "P2P 已开启 · 自动全球中继" else "P2P 已开启 · 自定义中继"
                                        } else {
                                            "仅局域网与 Tailscale 直连"
                                        }
                                        "${usbTransportMode.shortLabel} · $wirelessSummary"
                                    },
                                    fontSize = 12.sp,
                                    color = palette.inkSecondary
                                )
                            }
                            Icon(
                                imageVector = if (showAdvancedNetwork) VelaIcons.ChevronDown else VelaIcons.ChevronRight,
                                contentDescription = if (showAdvancedNetwork) "收起高级网络设置" else "展开高级网络设置",
                                tint = palette.inkSecondary,
                                modifier = Modifier.size(18.dp)
                            )
                        }

                        AnimatedVisibility(visible = showAdvancedNetwork) {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 16.dp)
                                    .padding(bottom = 14.dp),
                                verticalArrangement = Arrangement.spacedBy(12.dp)
                            ) {
                                HorizontalDivider(color = palette.borderSubtle)
                                Column(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalArrangement = Arrangement.spacedBy(8.dp)
                                ) {
                                    Text(
                                        text = "USB 有线传输（ADB）",
                                        fontSize = 14.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = palette.inkPrimary
                                    )
                                    SegmentedPillSelector(
                                        options = UsbTransportMode.entries,
                                        selected = usbTransportMode,
                                        labelOf = { it.shortLabel },
                                        onSelect = { mode ->
                                            usbTransportMode = mode
                                            VelaAppPrefs.setUsbTransportMode(context, mode)
                                        }
                                    )
                                    Text(
                                        text = usbTransportMode.subtitle,
                                        fontSize = 12.sp,
                                        color = palette.inkSecondary
                                    )
                                }
                                HorizontalDivider(color = palette.borderSubtle)
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Column(
                                        modifier = Modifier.weight(1f),
                                        verticalArrangement = Arrangement.spacedBy(2.dp)
                                    ) {
                                        Text(
                                            text = "启用公网 P2P 打洞兜底",
                                            fontSize = 14.sp,
                                            fontWeight = FontWeight.Medium,
                                            color = palette.inkPrimary
                                        )
                                        Text(
                                            text = "不占 VPN 槽位，可与 FlClash / Tailscale 共存",
                                            fontSize = 12.sp,
                                            color = palette.inkSecondary
                                        )
                                    }
                                    Spacer(Modifier.width(12.dp))
                                    Switch(
                                        checked = p2pEnabled,
                                        onCheckedChange = { enabled ->
                                            p2pEnabled = enabled
                                            VelaAppPrefs.setP2pEnabled(context, enabled)
                                        },
                                        colors = switchColors
                                    )
                                }

                                VelaSheetField(
                                    value = customRelayUrl,
                                    onValueChange = { url ->
                                        customRelayUrl = url
                                        VelaAppPrefs.setCustomRelayUrl(context, url)
                                    },
                                    label = "自定义 Relay 中继地址（可选）",
                                    placeholder = "留空使用自动全球中继"
                                )
                            }
                        }
                    }
                }

                // 4. 诊断与版本 — Channel selector, check, verified APK download & diagnostics log export
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "诊断与版本",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = palette.inkSecondary
                        )
                        Text(
                            text = "v${BuildConfig.VERSION_NAME}",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = palette.inkMuted
                        )
                    }

                    SegmentedPillSelector(
                        options = VelaUpdateChannel.entries,
                        selected = updateChannel,
                        labelOf = { it.label },
                        onSelect = { channel ->
                            updateChannel = channel
                            VelaAppPrefs.saveUpdateChannelKey(context, channel.key)
                            availableRelease = null
                            downloadedApk = null
                            updateStatusMessage = null
                        }
                    )

                    Surface(
                        color = palette.well,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, palette.borderSubtle),
                        modifier = Modifier.fillMaxWidth()
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 16.dp, vertical = 14.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp)
                        ) {
                            val release = availableRelease
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Column(
                                    modifier = Modifier.weight(1f),
                                    verticalArrangement = Arrangement.spacedBy(2.dp)
                                ) {
                                    Text(
                                        text = if (release != null) {
                                            "发现新版本 v${release.version}"
                                        } else {
                                            "当前版本 v${BuildConfig.VERSION_NAME}"
                                        },
                                        fontSize = 14.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = palette.inkPrimary
                                    )
                                    val subText = updateStatusMessage ?: if (release != null) {
                                        release.notes.ifBlank { "包含体验优化与问题修复" }
                                    } else {
                                        "来源：GitHub Releases (${updateChannel.label})"
                                    }
                                    Text(
                                        text = subText,
                                        fontSize = 12.sp,
                                        color = if (updateStatusIsError) palette.danger else palette.inkSecondary,
                                        maxLines = 2,
                                        overflow = TextOverflow.Ellipsis
                                    )
                                }

                                Spacer(Modifier.width(12.dp))

                                val readyApk = downloadedApk
                                when {
                                    isDownloadingUpdate && release != null -> {
                                        OutlinedButton(
                                            onClick = { switchDownloadSource(release) },
                                            shape = RoundedCornerShape(16.dp),
                                            border = BorderStroke(1.dp, palette.borderStrong),
                                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                            modifier = Modifier.height(30.dp)
                                        ) {
                                            Text("换源", fontSize = 12.sp, color = palette.inkPrimary)
                                        }
                                    }
                                    isDownloadingUpdate -> {
                                        CircularProgressIndicator(
                                            color = palette.accentPrimary,
                                            strokeWidth = 2.dp,
                                            modifier = Modifier.size(20.dp)
                                        )
                                    }
                                    readyApk != null -> {
                                        Button(
                                            onClick = { installDownloadedApk(readyApk) },
                                            colors = ButtonDefaults.buttonColors(containerColor = palette.success),
                                            shape = RoundedCornerShape(16.dp),
                                            contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                                            modifier = Modifier.height(34.dp)
                                        ) {
                                            Text("安装更新", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = palette.onSuccess)
                                        }
                                    }
                                    release != null -> {
                                        Button(
                                            onClick = { downloadUpdate(release) },
                                            colors = ButtonDefaults.buttonColors(containerColor = palette.ctaBg),
                                            shape = RoundedCornerShape(16.dp),
                                            contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                                            modifier = Modifier.height(34.dp)
                                        ) {
                                            Text("下载更新", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = palette.ctaInk)
                                        }
                                    }
                                    else -> {
                                        OutlinedButton(
                                            onClick = { checkUpdateManually(updateChannel) },
                                            enabled = !isCheckingUpdate,
                                            shape = RoundedCornerShape(16.dp),
                                            border = BorderStroke(1.dp, palette.borderStrong),
                                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                                            modifier = Modifier.height(34.dp)
                                        ) {
                                            if (isCheckingUpdate) {
                                                CircularProgressIndicator(
                                                    color = palette.accentPrimary,
                                                    strokeWidth = 2.dp,
                                                    modifier = Modifier.size(14.dp)
                                                )
                                                Spacer(Modifier.width(6.dp))
                                                Text("检查中…", fontSize = 12.sp, color = palette.inkPrimary)
                                            } else {
                                                Text("检查更新", fontSize = 12.sp, color = palette.inkPrimary)
                                            }
                                        }
                                    }
                                }
                            }

                            if (isDownloadingUpdate) {
                                if (downloadProgress in 0f..1f) {
                                    LinearProgressIndicator(
                                        progress = { downloadProgress },
                                        color = palette.accentPrimary,
                                        trackColor = palette.card,
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .height(4.dp)
                                            .clip(CircleShape)
                                    )
                                } else {
                                    LinearProgressIndicator(
                                        color = palette.accentPrimary,
                                        trackColor = palette.card,
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .height(4.dp)
                                            .clip(CircleShape)
                                    )
                                }
                            }
                        }
                    }

                    Surface(
                        color = palette.well,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, palette.borderSubtle),
                        modifier = Modifier.fillMaxWidth()
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 16.dp, vertical = 14.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(2.dp)
                            ) {
                                Text(
                                    text = "诊断日志",
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = palette.inkPrimary
                                )
                                Text(
                                    text = logExportStatus ?: "已自动脱敏 IP 与配对令牌",
                                    fontSize = 12.sp,
                                    color = if (logExportIsError) palette.danger else palette.inkSecondary,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }

                            Spacer(Modifier.width(12.dp))

                            OutlinedButton(
                                onClick = {
                                    if (isExportingLogs) return@OutlinedButton
                                    isExportingLogs = true
                                    logExportStatus = "正在生成脱敏日志…"
                                    logExportIsError = false
                                    coroutineScope.launch {
                                        val result = runCatching {
                                            withContext(Dispatchers.IO) {
                                                VelaDiagnosticLog.exportDiagnosticsFile(context)
                                            }
                                        }
                                        isExportingLogs = false
                                        result.onSuccess { logFile ->
                                            runCatching {
                                                val shareIntent = VelaDiagnosticLog.buildShareIntent(context, logFile)
                                                context.startActivity(shareIntent)
                                            }.onSuccess {
                                                logExportStatus = "已导出 ${logFile.name}"
                                                logExportIsError = false
                                            }.onFailure { err ->
                                                logExportStatus = "无法打开分享面板：${err.message ?: "未知错误"}"
                                                logExportIsError = true
                                            }
                                        }.onFailure { err ->
                                            logExportStatus = "导出失败：${err.message ?: "存储异常"}"
                                            logExportIsError = true
                                        }
                                    }
                                },
                                enabled = !isExportingLogs,
                                shape = RoundedCornerShape(16.dp),
                                border = BorderStroke(1.dp, palette.borderStrong),
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                                modifier = Modifier.height(34.dp)
                            ) {
                                if (isExportingLogs) {
                                    CircularProgressIndicator(
                                        color = palette.accentPrimary,
                                        strokeWidth = 2.dp,
                                        modifier = Modifier.size(14.dp)
                                    )
                                    Spacer(Modifier.width(6.dp))
                                    Text("导出中…", fontSize = 12.sp, color = palette.inkPrimary)
                                } else {
                                    Text("导出诊断日志", fontSize = 12.sp, color = palette.inkPrimary)
                                }
                            }
                        }
                    }
                }

                // 5. Quiet minimal footer with Vela Origami Sail mark + version + colophon
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 6.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Row(
                        horizontalArrangement = Arrangement.Center,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        VelaBrandMark(size = 20.dp)
                        Spacer(Modifier.width(8.dp))
                        Text(
                            text = "Vela v${BuildConfig.VERSION_NAME}",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = palette.inkSecondary
                        )
                    }
                    VelaLoveGeminiColophon(
                        textColor = palette.inkSecondary,
                        borderColor = palette.borderSubtle,
                        brandAccentColor = if (palette.isDark) Color(0xFFE09843) else palette.warning
                    )
                }
            }
        }
    }

    if (showQrScanner && supportsCameraQr) {
        VelaQrScannerOverlay(
            onPairingScanned = { payload ->
                applyPairingPayload(payload, autoConnect = true)
            },
            onDismiss = { showQrScanner = false },
            onPasteInstead = {
                showQrScanner = false
                showConfigSheet = true
                pastePairingFromClipboard(autoConnect = false)
            }
        )
    }

    cameraFreePairingHost?.let { targetDiscovered ->
        CameraFreePairingDialog(
            host = targetDiscovered,
            onDismiss = { cameraFreePairingHost = null },
            onPasteFromClipboard = {
                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                cm?.primaryClip
                    ?.takeIf { it.itemCount > 0 }
                    ?.getItemAt(0)
                    ?.coerceToText(context)
                    ?.toString()
            },
            onPairAndConnect = { payload ->
                cameraFreePairingHost = null
                applyPairingPayload(payload, autoConnect = true)
            }
        )
    }
}

@Composable
private fun <T> SegmentedPillSelector(
    options: List<T>,
    selected: T,
    labelOf: (T) -> String,
    onSelect: (T) -> Unit
) {
    val palette = LocalVelaEditorialPalette.current
    Surface(
        color = palette.well,
        shape = RoundedCornerShape(16.dp),
        border = BorderStroke(1.dp, palette.borderSubtle),
        modifier = Modifier.fillMaxWidth()
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(4.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            options.forEach { option ->
                val isSelected = option == selected
                Surface(
                    color = if (isSelected) palette.ctaBg else Color.Transparent,
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier
                        .weight(1f)
                        .height(38.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .velaTvFocusable(shape = RoundedCornerShape(12.dp))
                        .clickable { onSelect(option) }
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Text(
                            text = labelOf(option),
                            fontSize = 14.sp,
                            fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Medium,
                            color = if (isSelected) palette.ctaInk else palette.inkSecondary,
                            maxLines = 1
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun HostPreviewCard(
    previewBitmap: ImageBitmap?,
    previewBadgeLabel: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val palette = LocalVelaEditorialPalette.current
    Surface(
        color = palette.card,
        shape = RoundedCornerShape(28.dp),
        border = BorderStroke(1.dp, palette.borderSubtle),
        modifier = modifier
            .clip(RoundedCornerShape(28.dp))
            .velaTvFocusable(shape = RoundedCornerShape(28.dp))
            .clickable(onClick = onClick)
    ) {
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(vertical = 18.dp, horizontal = 20.dp),
            contentAlignment = Alignment.Center
        ) {
            if (previewBitmap != null) {
                Box(
                    modifier = Modifier
                        .fillMaxHeight()
                        .aspectRatio(
                            (previewBitmap.width.toFloat() / previewBitmap.height.toFloat())
                                .coerceIn(0.42f, 1.85f)
                        )
                        .clip(RoundedCornerShape(12.dp))
                        .border(1.dp, palette.borderStrong, RoundedCornerShape(12.dp))
                ) {
                    Image(
                        bitmap = previewBitmap,
                        contentDescription = previewBadgeLabel.ifBlank { "历史快照预览" },
                        contentScale = ContentScale.Crop,
                        modifier = Modifier.fillMaxSize()
                    )
                    if (previewBadgeLabel.isNotBlank()) {
                        Surface(
                            color = palette.glassPillHigh,
                            shape = RoundedCornerShape(10.dp),
                            border = BorderStroke(0.75.dp, palette.borderStrong),
                            modifier = Modifier
                                .align(Alignment.TopStart)
                                .padding(8.dp)
                        ) {
                            Text(
                                text = previewBadgeLabel,
                                fontSize = 10.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                            )
                        }
                    }
                }
            } else {
                MinimalMacWorkspacePlaceholder()
            }
        }
    }
}

private fun homeStatusColor(status: HomeHostStatus, palette: VelaEditorialPalette): Color = when (status) {
    HomeHostStatus.ONLINE_LAN -> palette.success
    HomeHostStatus.HOST_LOCKED -> palette.warning
    HomeHostStatus.OFFLINE -> palette.warning
    HomeHostStatus.NEEDS_REPAIR -> palette.danger
    HomeHostStatus.STANDBY_PAIRED -> palette.inkSecondary
}

@Composable
private fun RemainingSavedHostsSection(
    hosts: List<HomeHostCardModel>,
    onSelectHost: (SavedVelaHost) -> Unit,
    onQuickConnectHost: (HomeHostCardModel) -> Unit,
    onAddClick: () -> Unit
) {
    val palette = LocalVelaEditorialPalette.current
    Surface(
        color = palette.card,
        shape = RoundedCornerShape(18.dp),
        border = BorderStroke(1.dp, palette.borderSubtle),
        modifier = Modifier.fillMaxWidth()
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = "其他已保存电脑（按最近使用）",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = palette.inkSecondary
                )
                Box(
                    modifier = Modifier
                        .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                        .semantics {
                            contentDescription = "添加新电脑"
                            role = Role.Button
                        }
                        .velaTvFocusable(shape = RoundedCornerShape(12.dp))
                        .clickable(onClick = onAddClick),
                    contentAlignment = Alignment.Center
                ) {
                    Surface(
                        color = palette.well,
                        shape = RoundedCornerShape(12.dp),
                        border = BorderStroke(1.dp, palette.borderSubtle)
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp)
                        ) {
                            Icon(
                                imageVector = VelaIcons.Plus,
                                contentDescription = null,
                                tint = palette.inkPrimary,
                                modifier = Modifier.size(13.dp)
                            )
                            Text(
                                text = "添加",
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary
                            )
                        }
                    }
                }
            }

            hosts.forEach { model ->
                val statusColor = homeStatusColor(model.status, palette)
                val lastScreen = HomeHostHierarchy.resolveLastDisplayLabel(model.host)
                val actionLabel = when (model.primaryAction) {
                    HomeHostPrimaryAction.REPAIR_QR_SCAN -> "重配对"
                    HomeHostPrimaryAction.UNLOCK_AND_RESUME -> "解锁"
                    HomeHostPrimaryAction.RETRY_CONNECT -> "重试"
                    HomeHostPrimaryAction.RESUME_SESSION -> "继续"
                }
                Surface(
                    color = palette.well,
                    shape = RoundedCornerShape(14.dp),
                    border = BorderStroke(1.dp, palette.borderSubtle),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .velaTvFocusable(shape = RoundedCornerShape(14.dp))
                        .clickable { onSelectHost(model.host) }
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Box(
                            modifier = Modifier
                                .size(8.dp)
                                .background(statusColor, CircleShape)
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp)
                            ) {
                                Text(
                                    text = model.host.name,
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = palette.inkPrimary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f, fill = false)
                                )
                                Text(
                                    text = model.host.osShortTag,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = palette.inkSecondary
                                )
                            }
                            Text(
                                text = buildString {
                                    append(model.statusBadgeLabel)
                                    if (!lastScreen.isNullOrBlank()) {
                                        append(" · ")
                                        append(lastScreen)
                                    }
                                },
                                fontSize = 11.5.sp,
                                color = statusColor,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                        Box(
                            modifier = Modifier
                                .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                                .semantics {
                                    contentDescription = "${model.host.name}：$actionLabel"
                                    role = Role.Button
                                }
                                .velaTvFocusable(shape = RoundedCornerShape(10.dp))
                                .clickable { onQuickConnectHost(model) },
                            contentAlignment = Alignment.Center
                        ) {
                            Surface(
                                color = if (model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN) {
                                    palette.dangerSoft
                                } else {
                                    palette.accentSoft
                                },
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(
                                    1.dp,
                                    if (model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN) {
                                        palette.danger.copy(alpha = 0.45f)
                                    } else {
                                        palette.accentPrimary.copy(alpha = 0.45f)
                                    }
                                )
                            ) {
                                Text(
                                    text = actionLabel,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = if (model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN) {
                                        palette.danger
                                    } else {
                                        palette.accentPrimary
                                    },
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun HostIdentityBlock(
    model: HomeHostCardModel,
    networkLabel: String,
    alignment: Alignment.Horizontal,
    modifier: Modifier = Modifier
) {
    val palette = LocalVelaEditorialPalette.current
    val statusColor = homeStatusColor(model.status, palette)
    val statusSoft = when (model.status) {
        HomeHostStatus.ONLINE_LAN -> palette.successSoft
        HomeHostStatus.HOST_LOCKED, HomeHostStatus.OFFLINE -> palette.warningSoft
        HomeHostStatus.NEEDS_REPAIR -> palette.dangerSoft
        HomeHostStatus.STANDBY_PAIRED -> palette.well
    }
    val lastScreen = HomeHostHierarchy.resolveLastDisplayLabel(model.host)
    Column(
        modifier = modifier,
        horizontalAlignment = alignment,
        verticalArrangement = Arrangement.spacedBy(7.dp)
    ) {
        Surface(
            color = statusSoft,
            shape = CircleShape,
            border = BorderStroke(0.75.dp, statusColor.copy(alpha = 0.36f))
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .background(statusColor, CircleShape)
                )
                Text(
                    text = model.statusBadgeLabel,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = statusColor
                )
            }
        }
        Text(
            text = model.host.name.ifBlank { "My Computer" },
            fontSize = 26.sp,
            fontWeight = FontWeight.SemiBold,
            color = palette.inkPrimary,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis
        )
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            Icon(
                imageVector = VelaIcons.MacMonitor,
                contentDescription = null,
                tint = palette.inkSecondary,
                modifier = Modifier.size(15.dp)
            )
            Text(
                text = if (!lastScreen.isNullOrBlank()) {
                    "${model.host.osDisplayLabel} · 上次屏幕：$lastScreen"
                } else {
                    model.host.osDisplayLabel
                },
                fontSize = 13.5.sp,
                color = palette.inkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
            Text(
                text = "·",
                fontSize = 13.5.sp,
                color = palette.inkMuted
            )
            Icon(
                imageVector = VelaIcons.WifiSignal,
                contentDescription = null,
                tint = if (model.isLiveLanOnline) palette.success else palette.inkMuted,
                modifier = Modifier.size(15.dp)
            )
            Text(
                text = networkLabel,
                fontSize = 13.5.sp,
                color = palette.inkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
private fun HostPrimaryActionsRow(
    model: HomeHostCardModel,
    supportsCameraQr: Boolean = true,
    primaryFocusRequester: FocusRequester? = null,
    onPrimaryClick: () -> Unit,
    onConfigClick: () -> Unit
) {
    val palette = LocalVelaEditorialPalette.current
    val isRepair = model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN
    val isOffline = model.primaryAction == HomeHostPrimaryAction.RETRY_CONNECT
    val isLocked = model.primaryAction == HomeHostPrimaryAction.UNLOCK_AND_RESUME
    val primaryFill = if (isRepair) palette.danger else palette.ctaBg
    val primaryInk = if (isRepair) palette.onDanger else palette.ctaInk
    val effectivePrimaryLabel = if (isRepair && !supportsCameraQr) {
        "重新配对电脑"
    } else {
        model.primaryButtonLabel
    }

    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Surface(
            color = primaryFill,
            shape = RoundedCornerShape(28.dp),
            border = BorderStroke(
                1.dp,
                if (isRepair) palette.danger.copy(alpha = 0.65f) else palette.ctaHover.copy(alpha = 0.55f)
            ),
            modifier = Modifier
                .weight(1f)
                .heightIn(min = 56.dp)
                .clip(RoundedCornerShape(28.dp))
                .velaTvFocusable(
                    shape = RoundedCornerShape(28.dp),
                    accentColor = Color.White,
                    scaleOnFocus = 1.03f,
                    focusRequester = primaryFocusRequester
                )
                .semantics {
                    contentDescription = effectivePrimaryLabel
                    role = Role.Button
                }
                .clickable(onClick = onPrimaryClick)
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 14.dp),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically
            ) {
                if (isRepair && supportsCameraQr) {
                    Icon(
                        imageVector = VelaIcons.QrCode,
                        contentDescription = null,
                        tint = primaryInk,
                        modifier = Modifier.size(18.dp)
                    )
                    Spacer(Modifier.width(7.dp))
                } else if (isLocked) {
                    Icon(
                        imageVector = VelaIcons.Lock,
                        contentDescription = null,
                        tint = primaryInk,
                        modifier = Modifier.size(18.dp)
                    )
                    Spacer(Modifier.width(7.dp))
                } else if (isOffline) {
                    Icon(
                        imageVector = VelaIcons.Refresh,
                        contentDescription = null,
                        tint = primaryInk,
                        modifier = Modifier.size(18.dp)
                    )
                    Spacer(Modifier.width(7.dp))
                }
                Text(
                    text = effectivePrimaryLabel,
                    fontSize = 15.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = primaryInk,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
        }

        if (isOffline || isRepair) {
            Surface(
                color = palette.well,
                shape = RoundedCornerShape(28.dp),
                border = BorderStroke(1.dp, palette.borderStrong),
                modifier = Modifier
                    .heightIn(min = 56.dp)
                    .clip(RoundedCornerShape(28.dp))
                    .velaTvFocusable(shape = RoundedCornerShape(28.dp))
                    .semantics {
                        contentDescription = model.secondaryButtonLabel
                        role = Role.Button
                    }
                    .clickable(onClick = onConfigClick)
            ) {
                Box(
                    modifier = Modifier.padding(horizontal = 16.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Text(
                        text = model.secondaryButtonLabel,
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        color = palette.inkPrimary,
                        maxLines = 1
                    )
                }
            }
        } else {
            Surface(
                color = palette.well,
                shape = CircleShape,
                border = BorderStroke(1.dp, palette.borderSubtle),
                modifier = Modifier
                    .size(56.dp)
                    .clip(CircleShape)
                    .velaTvFocusable(shape = CircleShape)
                    .semantics {
                        contentDescription = "编辑主机配置"
                        role = Role.Button
                    }
                    .clickable(onClick = onConfigClick)
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = VelaIcons.MoreHorizontal,
                        contentDescription = null,
                        tint = palette.inkPrimary,
                        modifier = Modifier.size(22.dp)
                    )
                }
            }
        }
    }
}

/**
 * First-30-Seconds Onboarding Hero shown when no computers are paired yet:
 * - On phones/tablets with a camera: highlights QR scan as the single primary action.
 * - On Android TV / camera-less devices: puts nearby LAN computers (mDNS discovery) front-and-center
 *   for one-click camera-free pairing using the host's one-time verification code, plus paste/manual fallback.
 */
@Composable
private fun FirstRunOnboardingHero(
    isTwoPaneLandscape: Boolean,
    isTvMode: Boolean = false,
    supportsCameraQr: Boolean = true,
    discoveredHosts: List<DiscoveredVelaHost>,
    primaryFocusRequester: FocusRequester? = null,
    onScanQrClick: () -> Unit,
    onPastePairingClick: () -> Unit,
    onManualAddClick: () -> Unit,
    onSelectDiscoveredHost: (DiscoveredVelaHost) -> Unit,
    secondarySlot: (@Composable () -> Unit)? = null,
    modifier: Modifier = Modifier
) {
    val palette = LocalVelaEditorialPalette.current
    Column(
        modifier = modifier.verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(16.dp),
        horizontalAlignment = Alignment.CenterHorizontally
    ) {
        if (!supportsCameraQr) {
            // TV / Camera-Free First-Run Hero: nearby mDNS computers front-and-center!
            if (discoveredHosts.isNotEmpty()) {
                DiscoveredHostsSection(
                    hosts = discoveredHosts,
                    title = "附近局域网电脑（mDNS 自动发现 · 点击输入一次性验证码配对）",
                    showRequiresPairBadge = true,
                    pairBadgeLabel = "输入验证码配对",
                    firstItemFocusRequester = primaryFocusRequester,
                    onSelectHost = onSelectDiscoveredHost
                )
            }

            Surface(
                color = palette.card,
                shape = RoundedCornerShape(28.dp),
                border = BorderStroke(1.dp, palette.accentPrimary.copy(alpha = 0.25f)),
                modifier = Modifier.fillMaxWidth()
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = if (isTwoPaneLandscape) 32.dp else 22.dp, vertical = 24.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(14.dp)
                ) {
                    VelaBrandMark(size = 52.dp)
                    Text(
                        text = if (isTvMode) "把电视变成电脑的高刷大屏" else "连接你的 Mac 或 Windows",
                        fontSize = 22.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = palette.inkPrimary,
                        textAlign = TextAlign.Center
                    )
                    Text(
                        text = if (discoveredHosts.isEmpty()) {
                            "正在自动搜索同一局域网下的 Vela 电脑；也可粘贴电脑端配对信息或手动添加电脑。"
                        } else {
                            "选择上方局域网电脑并输入电脑端显示的「一次性验证码」即可完成加密配对。"
                        },
                        fontSize = 14.sp,
                        lineHeight = 20.sp,
                        color = palette.inkSecondary,
                        textAlign = TextAlign.Center
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp)
                    ) {
                        Surface(
                            color = palette.ctaBg,
                            shape = RoundedCornerShape(18.dp),
                            border = BorderStroke(1.dp, palette.ctaHover.copy(alpha = 0.55f)),
                            modifier = Modifier
                                .weight(1f)
                                .height(54.dp)
                                .clip(RoundedCornerShape(18.dp))
                                .velaTvFocusable(
                                    shape = RoundedCornerShape(18.dp),
                                    focusRequester = if (discoveredHosts.isEmpty()) primaryFocusRequester else null
                                )
                                .clickable(onClick = onManualAddClick)
                        ) {
                            Row(
                                modifier = Modifier.fillMaxSize(),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Icon(
                                    imageVector = VelaIcons.Plus,
                                    contentDescription = null,
                                    tint = palette.ctaInk,
                                    modifier = Modifier.size(18.dp)
                                )
                                Spacer(Modifier.width(8.dp))
                                Text(
                                    text = "手动添加电脑",
                                    fontSize = 15.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = palette.ctaInk
                                )
                            }
                        }
                        Surface(
                            color = palette.well,
                            shape = RoundedCornerShape(18.dp),
                            border = BorderStroke(1.dp, palette.borderStrong),
                            modifier = Modifier
                                .weight(1f)
                                .height(54.dp)
                                .clip(RoundedCornerShape(18.dp))
                                .velaTvFocusable(shape = RoundedCornerShape(18.dp))
                                .clickable(onClick = onPastePairingClick)
                        ) {
                            Row(
                                modifier = Modifier.fillMaxSize(),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Icon(
                                    imageVector = VelaIcons.Clipboard,
                                    contentDescription = null,
                                    tint = palette.inkPrimary,
                                    modifier = Modifier.size(18.dp)
                                )
                                Spacer(Modifier.width(8.dp))
                                Text(
                                    text = "粘贴配对信息",
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = palette.inkPrimary
                                )
                            }
                        }
                    }
                }
            }
        } else {
            Surface(
                color = palette.card,
                shape = RoundedCornerShape(28.dp),
                border = BorderStroke(1.dp, palette.accentPrimary.copy(alpha = 0.25f)),
                modifier = Modifier.fillMaxWidth()
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = if (isTwoPaneLandscape) 32.dp else 22.dp, vertical = 26.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(14.dp)
                ) {
                    VelaBrandMark(size = 56.dp)
                    Text(
                        text = "把手机变成电脑的极速副屏",
                        fontSize = 21.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = palette.inkPrimary,
                        textAlign = TextAlign.Center
                    )
                    Text(
                        text = "打开电脑端 Vela 显示配对二维码，扫码即可完成加密配对；同局域网设备也需扫码配对后方可连接。",
                        fontSize = 13.5.sp,
                        lineHeight = 20.sp,
                        color = palette.inkSecondary,
                        textAlign = TextAlign.Center
                    )
                    Spacer(Modifier.height(4.dp))
                    Surface(
                        color = palette.ctaBg,
                        shape = RoundedCornerShape(28.dp),
                        border = BorderStroke(1.dp, palette.ctaHover.copy(alpha = 0.55f)),
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(56.dp)
                            .clip(RoundedCornerShape(28.dp))
                            .velaTvFocusable(
                                shape = RoundedCornerShape(28.dp),
                                focusRequester = primaryFocusRequester
                            )
                            .semantics {
                                contentDescription = "扫码配对电脑"
                                role = Role.Button
                            }
                            .clickable(onClick = onScanQrClick)
                    ) {
                        Row(
                            modifier = Modifier.fillMaxSize(),
                            horizontalArrangement = Arrangement.Center,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Icon(
                                imageVector = VelaIcons.QrCode,
                                contentDescription = null,
                                tint = palette.ctaInk,
                                modifier = Modifier.size(20.dp)
                            )
                            Spacer(Modifier.width(8.dp))
                            Text(
                                text = "扫码配对",
                                fontSize = 17.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = palette.ctaInk
                            )
                        }
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Surface(
                            color = palette.well,
                            shape = RoundedCornerShape(16.dp),
                            border = BorderStroke(1.dp, palette.borderSubtle),
                            modifier = Modifier
                                .weight(1f)
                                .height(48.dp)
                                .clip(RoundedCornerShape(16.dp))
                                .velaTvFocusable(shape = RoundedCornerShape(16.dp))
                                .clickable(onClick = onPastePairingClick)
                        ) {
                            Row(
                                modifier = Modifier.fillMaxSize(),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Icon(
                                    imageVector = VelaIcons.Clipboard,
                                    contentDescription = null,
                                    tint = palette.inkPrimary,
                                    modifier = Modifier.size(16.dp)
                                )
                                Spacer(Modifier.width(6.dp))
                                Text(
                                    text = "粘贴并连接",
                                    fontSize = 13.5.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = palette.inkPrimary
                                )
                            }
                        }
                        Surface(
                            color = palette.well,
                            shape = RoundedCornerShape(16.dp),
                            border = BorderStroke(1.dp, palette.borderSubtle),
                            modifier = Modifier
                                .weight(1f)
                                .height(48.dp)
                                .clip(RoundedCornerShape(16.dp))
                                .velaTvFocusable(shape = RoundedCornerShape(16.dp))
                                .clickable(onClick = onManualAddClick)
                        ) {
                            Row(
                                modifier = Modifier.fillMaxSize(),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Icon(
                                    imageVector = VelaIcons.Plus,
                                    contentDescription = null,
                                    tint = palette.inkPrimary,
                                    modifier = Modifier.size(16.dp)
                                )
                                Spacer(Modifier.width(6.dp))
                                Text(
                                    text = "手动输入",
                                    fontSize = 13.5.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = palette.inkPrimary
                                )
                            }
                        }
                    }
                }
            }

            if (discoveredHosts.isNotEmpty()) {
                DiscoveredHostsSection(
                    hosts = discoveredHosts,
                    title = "局域网发现的电脑 · 需要扫码配对",
                    showRequiresPairBadge = true,
                    onSelectHost = onSelectDiscoveredHost
                )
            }
        }

        secondarySlot?.invoke()
    }
}

@Composable
private fun CircularIconButton(
    icon: ImageVector,
    contentDescription: String,
    showBadgeDot: Boolean = false,
    onClick: () -> Unit
) {
    val palette = LocalVelaEditorialPalette.current
    Box(
        modifier = Modifier
            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
            .semantics {
                this.contentDescription = contentDescription
                role = Role.Button
            }
            .velaTvFocusable(shape = CircleShape)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center
    ) {
        Box(modifier = Modifier.size(42.dp)) {
            Surface(
                color = palette.card,
                shape = CircleShape,
                border = BorderStroke(1.dp, palette.borderSubtle),
                modifier = Modifier.fillMaxSize()
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = icon,
                        contentDescription = null,
                        tint = palette.inkPrimary,
                        modifier = Modifier.size(20.dp)
                    )
                }
            }
            if (showBadgeDot) {
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(top = 1.dp, end = 1.dp)
                        .size(9.dp)
                        .background(palette.accentPrimary, CircleShape)
                        .border(1.5.dp, palette.canvas, CircleShape)
                )
            }
        }
    }
}

@Composable
private fun DiscoveredHostsSection(
    hosts: List<DiscoveredVelaHost>,
    title: String = "局域网发现的电脑",
    showRequiresPairBadge: Boolean = false,
    pairBadgeLabel: String = HomeHostHierarchy.DISCOVERED_REQUIRES_QR_LABEL,
    firstItemFocusRequester: FocusRequester? = null,
    onSelectHost: (DiscoveredVelaHost) -> Unit
) {
    val palette = LocalVelaEditorialPalette.current
    Surface(
        color = palette.card,
        shape = RoundedCornerShape(16.dp),
        border = BorderStroke(1.dp, palette.borderSubtle),
        modifier = Modifier.fillMaxWidth()
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .background(palette.accentPrimary, CircleShape)
                )
                Text(
                    text = title,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = palette.inkSecondary
                )
            }
            hosts.forEachIndexed { idx, host ->
                Surface(
                    color = palette.well,
                    shape = RoundedCornerShape(12.dp),
                    border = BorderStroke(1.dp, palette.borderSubtle),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 56.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .velaTvFocusable(
                            shape = RoundedCornerShape(12.dp),
                            focusRequester = if (idx == 0) firstItemFocusRequester else null
                        )
                        .clickable { onSelectHost(host) }
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 10.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp)
                        ) {
                            Text(
                                text = host.hostName,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                color = palette.inkPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                            Text(
                                text = host.lanIp,
                                fontSize = 12.sp,
                                color = palette.inkSecondary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            if (host.tailscaleIp.isNotBlank()) {
                                Surface(
                                    color = palette.accentSoft,
                                    shape = CircleShape,
                                    border = BorderStroke(1.dp, palette.accentPrimary.copy(alpha = 0.35f))
                                ) {
                                    Text(
                                        text = "Tailscale",
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = palette.accentPrimary,
                                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                                    )
                                }
                            }
                            if (showRequiresPairBadge) {
                                Surface(
                                    color = palette.warningSoft,
                                    shape = CircleShape,
                                    border = BorderStroke(1.dp, palette.warning.copy(alpha = 0.45f))
                                ) {
                                    Text(
                                        text = pairBadgeLabel,
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = palette.warning,
                                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)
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

@Composable
private fun MinimalMacWorkspacePlaceholder() {
    val palette = LocalVelaEditorialPalette.current
    Column(
        modifier = Modifier
            .fillMaxHeight()
            .aspectRatio(0.74f)
            .clip(RoundedCornerShape(18.dp))
            .background(palette.well)
            .border(1.dp, palette.borderStrong, RoundedCornerShape(18.dp))
            .padding(14.dp),
        verticalArrangement = Arrangement.SpaceBetween
    ) {
        Row(
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Box(Modifier.size(7.dp).background(Color(0xFFFF5F57), CircleShape))
            Box(Modifier.size(7.dp).background(Color(0xFFFEBC2E), CircleShape))
            Box(Modifier.size(7.dp).background(Color(0xFF28C840), CircleShape))
        }
        Column(
            modifier = Modifier.fillMaxWidth(),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            VelaBrandMark(size = 44.dp)
            Text(
                text = "副屏就绪",
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = palette.inkSecondary,
                textAlign = TextAlign.Center,
                maxLines = 1
            )
            Text(
                text = "连接后显示桌面预览",
                fontSize = 11.sp,
                color = palette.inkMuted,
                textAlign = TextAlign.Center,
                maxLines = 1
            )
        }
        Box(
            modifier = Modifier
                .align(Alignment.CenterHorizontally)
                .width(72.dp)
                .height(5.dp)
                .background(palette.borderSubtle, RoundedCornerShape(3.dp))
        )
    }
}

@Composable
private fun VelaSheetField(
    value: String,
    onValueChange: (String) -> Unit,
    label: String,
    placeholder: String
) {
    val palette = LocalVelaEditorialPalette.current
    OutlinedTextField(
        value = value,
        onValueChange = onValueChange,
        label = { Text(label, fontSize = 13.sp) },
        placeholder = { Text(placeholder, color = palette.inkMuted, fontSize = 14.sp) },
        singleLine = true,
        shape = RoundedCornerShape(14.dp),
        colors = OutlinedTextFieldDefaults.colors(
            focusedBorderColor = palette.accentPrimary,
            unfocusedBorderColor = palette.borderSubtle,
            focusedContainerColor = palette.well,
            unfocusedContainerColor = palette.well,
            focusedTextColor = palette.inkPrimary,
            unfocusedTextColor = palette.inkPrimary,
            focusedLabelColor = palette.accentPrimary,
            unfocusedLabelColor = palette.inkSecondary
        ),
        modifier = Modifier.fillMaxWidth()
    )
}
