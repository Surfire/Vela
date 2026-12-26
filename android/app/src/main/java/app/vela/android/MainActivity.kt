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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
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
import app.vela.android.ui.VelaBrandMark
import app.vela.android.ui.VelaColors
import app.vela.android.ui.VelaHaptics
import app.vela.android.ui.VelaIcons
import app.vela.android.ui.VelaLoveGeminiColophon
import app.vela.android.ui.VelaQrScannerOverlay
import app.vela.android.ui.VelaTheme
import app.vela.android.ui.applyVelaEdgeToEdge
import app.vela.android.ui.gesturePresetShortLabel
import app.vela.android.ui.gesturePresetSubtitle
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
            VelaTheme {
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
private fun VelaHomeScreen(
    refreshNonce: Int,
    openQrRequestNonce: Int,
    loadPreviewForHost: (String?) -> ImageBitmap?,
    onConnectHost: (SavedVelaHost, List<String>) -> Unit
) {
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
                    updateStatusMessage = context.getString(R.string.main_update_found_format, release.version)
                    updateStatusIsError = false
                } else {
                    updateStatusMessage = context.getString(R.string.main_update_up_to_date_format, BuildConfig.VERSION_NAME)
                    updateStatusIsError = false
                }
            }.onFailure { err ->
                updateStatusMessage = context.getString(R.string.main_update_check_failed_format, err.message ?: context.getString(R.string.main_update_network_error))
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
            context.getString(R.string.main_update_selecting_mirror)
        } else {
            context.getString(R.string.main_update_switching_mirror)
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
                    context.getString(R.string.main_update_verified_source_format, doneSource)
                } else {
                    context.getString(R.string.main_update_verified_tap)
                }
                updateStatusIsError = false
                isDownloadingUpdate = false
            } catch (ce: CancellationException) {
                throw ce
            } catch (t: Throwable) {
                downloadedApk = null
                updateStatusMessage = t.message ?: context.getString(R.string.main_update_download_failed)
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
            updateStatusMessage = context.getString(R.string.main_update_apk_expired)
            updateStatusIsError = true
            return
        }
        if (!VelaUpdateChecker.canRequestPackageInstalls(context)) {
            updateStatusMessage = context.getString(R.string.main_update_allow_install_hint)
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
            updateStatusMessage = context.getString(R.string.main_update_launch_installer_failed_format, t.message.orEmpty())
            updateStatusIsError = true
        }
    }

    var showConfigSheet by remember { mutableStateOf(false) }
    var showSettingsSheet by remember { mutableStateOf(false) }
    var showQrScanner by remember { mutableStateOf(false) }
    LaunchedEffect(openQrRequestNonce) {
        if (openQrRequestNonce > 0) {
            showQrScanner = true
        }
    }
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
                    markConnectedNow = autoConnect,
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
            sheetFeedback = context.getString(R.string.main_pairing_added_feedback) to false
            true
        } else {
            sheetFeedback = context.getString(R.string.main_pairing_invalid_clipboard) to true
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
    val networkLabel = remember(activeLan, activeRemote, activeP2p, context) {
        when {
            activeLan.isNotBlank() && activeRemote.isNotBlank() && activeP2p.isNotBlank() -> context.getString(R.string.main_endpoint_lan_remote_p2p)
            activeLan.isNotBlank() && activeRemote.isNotBlank() -> context.getString(R.string.main_endpoint_lan_remote)
            activeLan.isNotBlank() && activeP2p.isNotBlank() -> context.getString(R.string.main_endpoint_lan_p2p)
            activeLan.isNotBlank() -> context.getString(R.string.main_endpoint_lan_format, activeLan)
            activeRemote.isNotBlank() && activeP2p.isNotBlank() -> context.getString(R.string.main_endpoint_remote_p2p)
            activeRemote.isNotBlank() -> context.getString(R.string.main_endpoint_remote_format, activeRemote)
            activeP2p.isNotBlank() -> "P2P · ${activeP2p.take(10)}…"
            else -> context.getString(R.string.main_endpoint_empty_hint)
        }
    }

    val onPrimaryAction: () -> Unit = {
        val model = heroCardModel
        val target = selectedHost
        when {
            target == null || model == null -> showQrScanner = true
            model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN -> {
                VelaHaptics.tick(hostView)
                showQrScanner = true
            }
            target.hasAnyEndpoint -> {
                VelaHaptics.confirm(hostView)
                connectSavedHost(target)
            }
            else -> showQrScanner = true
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
            .background(VelaColors.OledBlack)
            .statusBarsPadding()
            .navigationBarsPadding(),
        contentAlignment = Alignment.TopCenter
    ) {
        // Balanced 2-pane hero on Tablets & Unfolded Foldables; centered column on tall/narrow screens.
        val isTwoPaneLandscape = maxWidth >= 600.dp && maxHeight < maxWidth * 1.15f
        val containerMaxWidth = if (isTwoPaneLandscape) 980.dp else 540.dp

        Column(
            modifier = Modifier
                .fillMaxSize()
                .widthIn(max = containerMaxWidth)
                .padding(horizontal = 20.dp, vertical = 12.dp)
        ) {
            // Top minimal circular icon buttons
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                CircularIconButton(
                    icon = VelaIcons.Settings,
                    contentDescription = stringResource(R.string.common_settings),
                    showBadgeDot = availableRelease != null,
                    onClick = { showSettingsSheet = true }
                )
                Row(
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    CircularIconButton(
                        icon = VelaIcons.QrCode,
                        contentDescription = stringResource(R.string.main_cd_scan_qr),
                        onClick = { showQrScanner = true }
                    )
                    CircularIconButton(
                        icon = VelaIcons.Plus,
                        contentDescription = stringResource(R.string.main_cd_add_computer),
                        onClick = { openAddHostSheet() }
                    )
                }
            }

            Spacer(Modifier.height(if (isTwoPaneLandscape) 14.dp else 18.dp))

            // Brand mark + large bold header
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                VelaBrandMark(size = 34.dp)
                Text(
                    text = stringResource(R.string.main_computers_title),
                    fontSize = 34.sp,
                    fontWeight = FontWeight.Bold,
                    color = VelaColors.TextPrimary,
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
                        color = VelaColors.AccentCyan,
                        strokeWidth = 2.dp,
                        modifier = Modifier.size(22.dp)
                    )
                }
            } else if (savedHosts.isEmpty()) {
                // First-30-Seconds Onboarding Hero: QR scan as single primary action;
                // discovered mDNS hosts explicitly state "需要扫码配对".
                FirstRunOnboardingHero(
                    isTwoPaneLandscape = isTwoPaneLandscape,
                    discoveredHosts = unpairedDiscoveredHosts,
                    onScanQrClick = {
                        VelaHaptics.tick(hostView)
                        showQrScanner = true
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
                    onSelectDiscoveredNeedsQr = { _ ->
                        VelaHaptics.tick(hostView)
                        showQrScanner = true
                    },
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
                        previewBadgeLabel = activeModel.resolvePreviewBadgeLabel(context),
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
                                        showQrScanner = true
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
                                title = stringResource(R.string.main_lan_discovered_new_title),
                                showRequiresPairBadge = true,
                                onSelectHost = { _ ->
                                    VelaHaptics.tick(hostView)
                                    showQrScanner = true
                                }
                            )
                        }
                    }
                }
            } else {
                val activeModel = heroCardModel!!
                // Scrollable single-column returning-user home hierarchy for Phone & Portrait Tablet:
                // 1. Prominent 1-Tap Resume Hero Card ("继续到 <Host> · <上次屏幕>")
                // 2. Remaining Saved Hosts sorted by Most Recently Used
                // 3. Unpaired mDNS LAN devices explicitly marked "需要扫码配对"
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f)
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(16.dp)
                ) {
                    HostPreviewCard(
                        previewBitmap = previewBitmap,
                        previewBadgeLabel = activeModel.resolvePreviewBadgeLabel(context),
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
                                    showQrScanner = true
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
                            title = stringResource(R.string.main_lan_discovered_new_title),
                            showRequiresPairBadge = true,
                            onSelectHost = { _ ->
                                VelaHaptics.tick(hostView)
                                showQrScanner = true
                            }
                        )
                    }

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
            containerColor = VelaColors.SheetSurface,
            contentColor = VelaColors.TextPrimary,
            dragHandle = { BottomSheetDefaults.DragHandle(color = VelaColors.HairlineStrong) }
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
                    text = stringResource(if (editingHostId != null) R.string.main_sheet_edit_host else R.string.main_sheet_add_host),
                    fontSize = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Text(
                    text = stringResource(R.string.main_sheet_multi_host_hint),
                    fontSize = 13.sp,
                    color = VelaColors.TextSecondary
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Surface(
                        color = VelaColors.ElevatedSurface,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp)
                            .clip(RoundedCornerShape(14.dp))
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
                                tint = VelaColors.AccentBlue,
                                modifier = Modifier.size(18.dp)
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = stringResource(R.string.main_scan_qr_pair),
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                        }
                    }

                    Surface(
                        color = VelaColors.ElevatedSurface,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .clickable { pastePairingFromClipboard() }
                    ) {
                        Row(
                            modifier = Modifier.fillMaxSize(),
                            horizontalArrangement = Arrangement.Center,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Icon(
                                imageVector = VelaIcons.Clipboard,
                                contentDescription = null,
                                tint = VelaColors.TextPrimary,
                                modifier = Modifier.size(17.dp)
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = stringResource(R.string.main_paste_pairing_code),
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                        }
                    }
                }

                sheetFeedback?.let { (message, isError) ->
                    Text(
                        text = message,
                        fontSize = 12.sp,
                        color = if (isError) VelaColors.DestructiveRed else VelaColors.ConnectedGreen
                    )
                }

                if (discoveredHosts.isNotEmpty()) {
                    DiscoveredHostsSection(
                        hosts = discoveredHosts,
                        title = stringResource(R.string.main_sheet_lan_tap_fill),
                        onSelectHost = { host ->
                            formName = host.hostName.ifBlank { formName.ifBlank { "My Computer" } }
                            formLanIp = host.lanIp
                            formRemoteIp = host.tailscaleIp
                            formPort = host.port.toString()
                            formHostOs = host.hostOs
                            if (host.fullFingerprint.isNotBlank()) {
                                formFingerprint = host.fullFingerprint
                            }
                            showManualHostForm = true
                            sheetFeedback = context.getString(R.string.main_sheet_lan_filled_format, host.hostName) to false
                        }
                    )
                }

                // Progressive disclosure: tuck the 6-field manual form behind an expandable toggle when adding a new host
                if (editingHostId == null) {
                    Surface(
                        color = VelaColors.CardSurface,
                        shape = RoundedCornerShape(14.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(14.dp))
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
                                text = stringResource(R.string.main_sheet_manual_advanced),
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Icon(
                                imageVector = if (showManualHostForm) VelaIcons.ChevronDown else VelaIcons.ChevronRight,
                                contentDescription = stringResource(if (showManualHostForm) R.string.main_sheet_cd_collapse_manual else R.string.main_sheet_cd_expand_manual),
                                tint = VelaColors.TextSecondary,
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
                            label = stringResource(R.string.main_field_host_name_label),
                            placeholder = stringResource(R.string.main_field_host_name_placeholder)
                        )
                        VelaSheetField(
                            value = formLanIp,
                            onValueChange = { formLanIp = it },
                            label = stringResource(R.string.main_field_lan_ip_label),
                            placeholder = stringResource(R.string.main_field_lan_ip_placeholder)
                        )
                        VelaSheetField(
                            value = formRemoteIp,
                            onValueChange = { formRemoteIp = it },
                            label = stringResource(R.string.main_field_remote_ip_label),
                            placeholder = stringResource(R.string.main_field_remote_ip_placeholder)
                        )
                        VelaSheetField(
                            value = formPort,
                            onValueChange = { formPort = it },
                            label = stringResource(R.string.main_field_port_label),
                            placeholder = "47890"
                        )
                        VelaSheetField(
                            value = formFingerprint,
                            onValueChange = { formFingerprint = it },
                            label = stringResource(R.string.main_field_fingerprint_label),
                            placeholder = stringResource(R.string.main_field_fingerprint_placeholder)
                        )
                        VelaSheetField(
                            value = formP2pEndpointId,
                            onValueChange = { formP2pEndpointId = it },
                            label = stringResource(R.string.main_field_p2p_label),
                            placeholder = stringResource(R.string.main_field_p2p_placeholder)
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
                                Text(stringResource(R.string.main_action_clear_fingerprint), color = VelaColors.DestructiveRed, fontSize = 13.sp)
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
                                    sheetFeedback = context.getString(R.string.main_feedback_cleared_unlock_password) to false
                                },
                                contentPadding = PaddingValues(horizontal = 4.dp, vertical = 0.dp)
                            ) {
                                Text(stringResource(R.string.main_action_clear_unlock_password), color = VelaColors.DestructiveRed, fontSize = 13.sp)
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
                                Text(stringResource(R.string.main_action_delete_host), color = VelaColors.DestructiveRed, fontSize = 13.sp)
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
                                            hostOs = osVal
                                        )
                                    }
                                    hostSnapshot = updated
                                    userManuallySelectedHost = true
                                    manualSelectedHostId = saved.id
                                    showConfigSheet = false
                                }
                            } else {
                                sheetFeedback = context.getString(R.string.main_error_endpoint_required) to true
                            }
                        },
                        shape = RoundedCornerShape(24.dp),
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        modifier = Modifier
                            .weight(1f)
                            .height(48.dp)
                    ) {
                        Text(stringResource(R.string.main_action_save_only), color = VelaColors.TextPrimary)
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
                                            markConnectedNow = true
                                        )
                                    }
                                    hostSnapshot = updated
                                    userManuallySelectedHost = false
                                    manualSelectedHostId = saved.id
                                    showConfigSheet = false
                                    connectSavedHost(saved)
                                }
                            } else {
                                sheetFeedback = context.getString(R.string.main_error_endpoint_required) to true
                            }
                        },
                        colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                        shape = RoundedCornerShape(24.dp),
                        modifier = Modifier
                            .weight(1.3f)
                            .height(48.dp)
                    ) {
                        Text(stringResource(R.string.main_action_save_and_connect), fontWeight = FontWeight.SemiBold, color = VelaColors.OnAccent)
                    }
                }
            }
        }
    }

    // Real, Ultra-Clean Settings Sheet
    if (showSettingsSheet) {
        val settingsSheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        ModalBottomSheet(
            onDismissRequest = { showSettingsSheet = false },
            sheetState = settingsSheetState,
            containerColor = VelaColors.SheetSurface,
            contentColor = VelaColors.TextPrimary,
            dragHandle = { BottomSheetDefaults.DragHandle(color = VelaColors.HairlineStrong) }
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
                    text = stringResource(R.string.common_settings),
                    fontSize = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )

                // 1. 副屏字号 — 3-pill segmented selector
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = stringResource(R.string.main_settings_display_scale),
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextSecondary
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

                // 2. 默认操控 — 2-pill selector
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = stringResource(R.string.main_settings_default_input),
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextSecondary
                    )
                    SegmentedPillSelector(
                        options = listOf(false, true),
                        selected = defaultDirectTouch,
                        labelOf = { if (it) context.getString(R.string.main_settings_input_direct) else context.getString(R.string.main_settings_input_trackpad) },
                        onSelect = { direct ->
                            defaultDirectTouch = direct
                            VelaAppPrefs.saveDefaultDirectTouch(context, direct)
                        }
                    )
                }

                // 2b. 触控板手势预设 — 3-pill selector
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = stringResource(R.string.main_settings_gesture_preset),
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextSecondary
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
                        color = VelaColors.TextSecondary
                    )
                }

                // 3. 点击输入框自动弹键盘 — Material 3 Switch
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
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
                            text = stringResource(R.string.main_settings_auto_keyboard),
                            fontSize = 15.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextPrimary
                        )
                        Switch(
                            checked = autoShowKeyboard,
                            onCheckedChange = { enabled ->
                                autoShowKeyboard = enabled
                                VelaAppPrefs.saveAutoShowKeyboard(context, enabled)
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

                // 4. 远程音频（默认开启）— Material 3 Switch
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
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
                                text = stringResource(R.string.main_settings_remote_audio),
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = stringResource(R.string.main_settings_remote_audio_desc),
                                fontSize = 12.sp,
                                color = VelaColors.TextSecondary
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Switch(
                            checked = remoteAudioEnabled,
                            onCheckedChange = { enabled ->
                                remoteAudioEnabled = enabled
                                VelaAppPrefs.setRemoteAudioEnabled(context, enabled)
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

                // 5. 双向剪贴板同步 — Material 3 Switch
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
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
                                text = stringResource(R.string.main_settings_clipboard_sync),
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = stringResource(R.string.main_settings_clipboard_sync_desc),
                                fontSize = 12.sp,
                                color = VelaColors.TextSecondary
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Switch(
                            checked = clipboardSyncEnabled,
                            onCheckedChange = { enabled ->
                                clipboardSyncEnabled = enabled
                                VelaAppPrefs.setClipboardSyncEnabled(context, enabled)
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

                // 5b. 外接键盘 Ctrl <-> ⌘ 互换 (macOS)
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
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
                                text = stringResource(R.string.main_settings_swap_ctrl_cmd),
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = stringResource(R.string.main_settings_swap_ctrl_cmd_desc),
                                fontSize = 12.sp,
                                color = VelaColors.TextSecondary
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Switch(
                            checked = swapCtrlCmdEnabled,
                            onCheckedChange = { enabled ->
                                swapCtrlCmdEnabled = enabled
                                VelaAppPrefs.setSwapCtrlCmdEnabled(context, enabled)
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

                // 5c. 自动接收电脑发来的文件（默认关闭，需逐次确认）
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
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
                                text = stringResource(R.string.main_settings_auto_accept_files),
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = stringResource(R.string.main_settings_auto_accept_files_desc),
                                fontSize = 12.sp,
                                color = VelaColors.TextSecondary
                            )
                        }
                        Spacer(Modifier.width(12.dp))
                        Switch(
                            checked = autoAcceptFilesEnabled,
                            onCheckedChange = { enabled ->
                                autoAcceptFilesEnabled = enabled
                                VelaAppPrefs.setAutoAcceptFilesEnabled(context, enabled)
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

                // 5d. 后台保活（通知与电池无限制）
                val keepaliveDot = if (keepaliveHealth.isOptimal) VelaColors.ConnectedGreen else VelaColors.WarningAmber
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(16.dp),
                    border = BorderStroke(
                        1.dp,
                        if (keepaliveHealth.isOptimal) VelaColors.Hairline else VelaColors.WarningAmber.copy(alpha = 0.42f)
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
                                text = stringResource(R.string.main_settings_keepalive),
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = stringResource(keepaliveHealth.summaryLabelRes),
                                fontSize = 12.sp,
                                color = if (keepaliveHealth.isOptimal) VelaColors.TextSecondary else VelaColors.WarningAmber
                            )
                        }
                        if (!keepaliveHealth.isOptimal) {
                            Surface(
                                color = VelaColors.AccentSoft,
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.45f))
                            ) {
                                Text(
                                    text = stringResource(if (!keepaliveHealth.notificationsGranted) R.string.main_settings_enable_notifications else R.string.main_settings_go_settings),
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.AccentCyan,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                                )
                            }
                        } else {
                            Icon(
                                imageVector = VelaIcons.ChevronRight,
                                contentDescription = stringResource(R.string.main_settings_cd_battery_opt),
                                tint = VelaColors.TextSecondary,
                                modifier = Modifier.size(18.dp)
                            )
                        }
                    }
                }

                // 6. Collapsible 网络与 P2P 打洞（高级）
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
                                    text = stringResource(R.string.main_settings_network_p2p),
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary
                                )
                                Text(
                                    text = if (usbTransportMode == UsbTransportMode.USB_ONLY) {
                                        stringResource(R.string.main_settings_network_usb_only)
                                    } else {
                                        val wirelessSummary = if (p2pEnabled) {
                                            stringResource(if (customRelayUrl.isBlank()) R.string.main_settings_network_p2p_auto else R.string.main_settings_network_p2p_custom)
                                        } else {
                                            stringResource(R.string.main_settings_network_lan_ts_only)
                                        }
                                        "${usbTransportMode.shortLabel} · $wirelessSummary"
                                    },
                                    fontSize = 12.sp,
                                    color = VelaColors.TextSecondary
                                )
                            }
                            Icon(
                                imageVector = if (showAdvancedNetwork) VelaIcons.ChevronDown else VelaIcons.ChevronRight,
                                contentDescription = stringResource(if (showAdvancedNetwork) R.string.main_settings_cd_collapse_network else R.string.main_settings_cd_expand_network),
                                tint = VelaColors.TextSecondary,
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
                                HorizontalDivider(color = VelaColors.Divider)
                                Column(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalArrangement = Arrangement.spacedBy(8.dp)
                                ) {
                                    Text(
                                        text = stringResource(R.string.main_settings_usb_adb),
                                        fontSize = 14.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = VelaColors.TextPrimary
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
                                        color = VelaColors.TextSecondary
                                    )
                                }
                                HorizontalDivider(color = VelaColors.Divider)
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
                                            text = stringResource(R.string.main_settings_enable_p2p),
                                            fontSize = 14.sp,
                                            fontWeight = FontWeight.Medium,
                                            color = VelaColors.TextPrimary
                                        )
                                        Text(
                                            text = stringResource(R.string.main_settings_enable_p2p_desc),
                                            fontSize = 12.sp,
                                            color = VelaColors.TextSecondary
                                        )
                                    }
                                    Spacer(Modifier.width(12.dp))
                                    Switch(
                                        checked = p2pEnabled,
                                        onCheckedChange = { enabled ->
                                            p2pEnabled = enabled
                                            VelaAppPrefs.setP2pEnabled(context, enabled)
                                        },
                                        colors = SwitchDefaults.colors(
                                            checkedThumbColor = Color.White,
                                            checkedTrackColor = VelaColors.AccentBlue,
                                            uncheckedThumbColor = VelaColors.TextSecondary,
                                            uncheckedTrackColor = VelaColors.ElevatedSurface,
                                            uncheckedBorderColor = VelaColors.HairlineStrong
                                        )
                                    )
                                }

                                VelaSheetField(
                                    value = customRelayUrl,
                                    onValueChange = { url ->
                                        customRelayUrl = url
                                        VelaAppPrefs.setCustomRelayUrl(context, url)
                                    },
                                    label = stringResource(R.string.main_settings_custom_relay_label),
                                    placeholder = stringResource(R.string.main_settings_custom_relay_placeholder)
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
                            text = stringResource(R.string.main_settings_diagnostics_version),
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextSecondary
                        )
                        Text(
                            text = "v${BuildConfig.VERSION_NAME}",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextTertiary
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
                        color = VelaColors.CardSurface,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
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
                                            stringResource(R.string.main_update_found_format, release.version)
                                        } else {
                                            stringResource(R.string.main_settings_current_version_format, BuildConfig.VERSION_NAME)
                                        },
                                        fontSize = 14.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = VelaColors.TextPrimary
                                    )
                                    val subText = updateStatusMessage ?: if (release != null) {
                                        release.notes.ifBlank { stringResource(R.string.main_settings_default_release_notes) }
                                    } else {
                                        stringResource(R.string.main_settings_update_source_format, updateChannel.label)
                                    }
                                    Text(
                                        text = subText,
                                        fontSize = 12.sp,
                                        color = if (updateStatusIsError) VelaColors.DestructiveRed else VelaColors.TextSecondary,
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
                                            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                            modifier = Modifier.height(30.dp)
                                        ) {
                                            Text(stringResource(R.string.main_settings_switch_mirror), fontSize = 12.sp, color = VelaColors.TextPrimary)
                                        }
                                    }
                                    isDownloadingUpdate -> {
                                        CircularProgressIndicator(
                                            color = VelaColors.AccentBlue,
                                            strokeWidth = 2.dp,
                                            modifier = Modifier.size(20.dp)
                                        )
                                    }
                                    readyApk != null -> {
                                        Button(
                                            onClick = { installDownloadedApk(readyApk) },
                                            colors = ButtonDefaults.buttonColors(containerColor = VelaColors.ConnectedGreen),
                                            shape = RoundedCornerShape(16.dp),
                                            contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                                            modifier = Modifier.height(34.dp)
                                        ) {
                                            Text(stringResource(R.string.main_settings_install_update), fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = VelaColors.OnConnectedGreen)
                                        }
                                    }
                                    release != null -> {
                                        Button(
                                            onClick = { downloadUpdate(release) },
                                            colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                                            shape = RoundedCornerShape(16.dp),
                                            contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                                            modifier = Modifier.height(34.dp)
                                        ) {
                                            Text(stringResource(R.string.main_settings_download_update), fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = VelaColors.OnAccent)
                                        }
                                    }
                                    else -> {
                                        OutlinedButton(
                                            onClick = { checkUpdateManually(updateChannel) },
                                            enabled = !isCheckingUpdate,
                                            shape = RoundedCornerShape(16.dp),
                                            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                                            modifier = Modifier.height(34.dp)
                                        ) {
                                            if (isCheckingUpdate) {
                                                CircularProgressIndicator(
                                                    color = VelaColors.AccentBlue,
                                                    strokeWidth = 2.dp,
                                                    modifier = Modifier.size(14.dp)
                                                )
                                                Spacer(Modifier.width(6.dp))
                                                Text(stringResource(R.string.main_settings_checking_updates), fontSize = 12.sp, color = VelaColors.TextPrimary)
                                            } else {
                                                Text(stringResource(R.string.main_settings_check_updates), fontSize = 12.sp, color = VelaColors.TextPrimary)
                                            }
                                        }
                                    }
                                }
                            }

                            if (isDownloadingUpdate) {
                                if (downloadProgress in 0f..1f) {
                                    LinearProgressIndicator(
                                        progress = { downloadProgress },
                                        color = VelaColors.AccentBlue,
                                        trackColor = VelaColors.ElevatedSurface,
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .height(4.dp)
                                            .clip(CircleShape)
                                    )
                                } else {
                                    LinearProgressIndicator(
                                        color = VelaColors.AccentBlue,
                                        trackColor = VelaColors.ElevatedSurface,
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
                        color = VelaColors.CardSurface,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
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
                                    text = stringResource(R.string.main_settings_diag_logs),
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = VelaColors.TextPrimary
                                )
                                Text(
                                    text = logExportStatus ?: stringResource(R.string.main_settings_diag_sanitized_hint),
                                    fontSize = 12.sp,
                                    color = if (logExportIsError) VelaColors.DestructiveRed else VelaColors.TextSecondary,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }

                            Spacer(Modifier.width(12.dp))

                            OutlinedButton(
                                onClick = {
                                    if (isExportingLogs) return@OutlinedButton
                                    isExportingLogs = true
                                    logExportStatus = context.getString(R.string.main_settings_diag_generating)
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
                                                logExportStatus = context.getString(R.string.main_settings_diag_exported_format, logFile.name)
                                                logExportIsError = false
                                            }.onFailure { err ->
                                                logExportStatus = context.getString(R.string.main_settings_diag_share_failed_format, err.message ?: context.getString(R.string.common_unknown_error))
                                                logExportIsError = true
                                            }
                                        }.onFailure { err ->
                                            logExportStatus = context.getString(R.string.main_settings_diag_export_failed_format, err.message ?: context.getString(R.string.main_settings_diag_storage_error))
                                            logExportIsError = true
                                        }
                                    }
                                },
                                enabled = !isExportingLogs,
                                shape = RoundedCornerShape(16.dp),
                                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                                modifier = Modifier.height(34.dp)
                            ) {
                                if (isExportingLogs) {
                                    CircularProgressIndicator(
                                        color = VelaColors.AccentBlue,
                                        strokeWidth = 2.dp,
                                        modifier = Modifier.size(14.dp)
                                    )
                                    Spacer(Modifier.width(6.dp))
                                    Text(stringResource(R.string.main_settings_diag_exporting), fontSize = 12.sp, color = VelaColors.TextPrimary)
                                } else {
                                    Text(stringResource(R.string.main_settings_diag_export_btn), fontSize = 12.sp, color = VelaColors.TextPrimary)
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
                            color = VelaColors.TextSecondary
                        )
                    }
                    VelaLoveGeminiColophon()
                }
            }
        }
    }

    if (showQrScanner) {
        VelaQrScannerOverlay(
            onPairingScanned = { payload ->
                applyPairingPayload(payload, autoConnect = true)
            },
            onDismiss = { showQrScanner = false },
            onPasteInstead = {
                showQrScanner = false
                showConfigSheet = true
                pastePairingFromClipboard()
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
    Surface(
        color = VelaColors.CardSurface,
        shape = RoundedCornerShape(16.dp),
        border = BorderStroke(1.dp, VelaColors.Hairline),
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
                    color = if (isSelected) VelaColors.AccentBlue else Color.Transparent,
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier
                        .weight(1f)
                        .height(38.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .clickable { onSelect(option) }
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Text(
                            text = labelOf(option),
                            fontSize = 14.sp,
                            fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Medium,
                            color = if (isSelected) VelaColors.OnAccent else VelaColors.TextSecondary,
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
    Surface(
        color = VelaColors.CardSurface,
        shape = RoundedCornerShape(28.dp),
        border = BorderStroke(1.dp, VelaColors.Hairline),
        modifier = modifier
            .clip(RoundedCornerShape(28.dp))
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
                        .border(1.dp, VelaColors.HairlineStrong, RoundedCornerShape(12.dp))
                ) {
                    Image(
                        bitmap = previewBitmap,
                        contentDescription = previewBadgeLabel.ifBlank { stringResource(R.string.home_preview_cd_default) },
                        contentScale = ContentScale.Crop,
                        modifier = Modifier.fillMaxSize()
                    )
                    if (previewBadgeLabel.isNotBlank()) {
                        Surface(
                            color = VelaColors.GlassPillHigh.copy(alpha = 0.90f),
                            shape = RoundedCornerShape(10.dp),
                            border = BorderStroke(0.75.dp, VelaColors.HairlineStrong),
                            modifier = Modifier
                                .align(Alignment.TopStart)
                                .padding(8.dp)
                        ) {
                            Text(
                                text = previewBadgeLabel,
                                fontSize = 10.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary,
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

private fun homeStatusColor(status: HomeHostStatus): Color = when (status) {
    HomeHostStatus.ONLINE_LAN -> VelaColors.ConnectedGreen
    HomeHostStatus.HOST_LOCKED -> VelaColors.WarningAmber
    HomeHostStatus.OFFLINE -> VelaColors.WarningAmber
    HomeHostStatus.NEEDS_REPAIR -> VelaColors.DestructiveRed
    HomeHostStatus.STANDBY_PAIRED -> VelaColors.TextSecondary
}

@Composable
private fun RemainingSavedHostsSection(
    hosts: List<HomeHostCardModel>,
    onSelectHost: (SavedVelaHost) -> Unit,
    onQuickConnectHost: (HomeHostCardModel) -> Unit,
    onAddClick: () -> Unit
) {
    Surface(
        color = VelaColors.CardSurface,
        shape = RoundedCornerShape(18.dp),
        border = BorderStroke(1.dp, VelaColors.Hairline),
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
                    text = stringResource(R.string.main_other_saved_hosts),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextSecondary
                )
                val addComputerCd = stringResource(R.string.main_cd_add_computer)
                Box(
                    modifier = Modifier
                        .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
                        .semantics {
                            contentDescription = addComputerCd
                            role = Role.Button
                        }
                        .clickable(onClick = onAddClick),
                    contentAlignment = Alignment.Center
                ) {
                    Surface(
                        color = VelaColors.ElevatedSurface,
                        shape = RoundedCornerShape(12.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline)
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp)
                        ) {
                            Icon(
                                imageVector = VelaIcons.Plus,
                                contentDescription = null,
                                tint = VelaColors.TextPrimary,
                                modifier = Modifier.size(13.dp)
                            )
                            Text(
                                text = stringResource(R.string.common_add),
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                        }
                    }
                }
            }

            hosts.forEach { model ->
                val statusColor = homeStatusColor(model.status)
                val context = LocalContext.current
                val lastScreen = model.lastDisplayLabel?.resolve(context)
                val actionLabel = when (model.primaryAction) {
                    HomeHostPrimaryAction.REPAIR_QR_SCAN -> stringResource(R.string.common_repair)
                    HomeHostPrimaryAction.UNLOCK_AND_RESUME -> stringResource(R.string.common_unlock)
                    HomeHostPrimaryAction.RETRY_CONNECT -> stringResource(R.string.common_retry)
                    HomeHostPrimaryAction.RESUME_SESSION -> stringResource(R.string.common_resume)
                }
                Surface(
                    color = VelaColors.ElevatedSurface,
                    shape = RoundedCornerShape(14.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 54.dp)
                        .clip(RoundedCornerShape(14.dp))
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
                                    color = VelaColors.TextPrimary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f, fill = false)
                                )
                                Text(
                                    text = model.host.osShortTag,
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextSecondary
                                )
                            }
                            Text(
                                text = buildString {
                                    append(model.resolveStatusBadgeLabel(context))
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
                                .clickable { onQuickConnectHost(model) },
                            contentAlignment = Alignment.Center
                        ) {
                            Surface(
                                color = if (model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN) {
                                    VelaColors.DestructiveRed.copy(alpha = 0.16f)
                                } else {
                                    VelaColors.AccentCyan.copy(alpha = 0.16f)
                                },
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(
                                    1.dp,
                                    if (model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN) {
                                        VelaColors.DestructiveRed.copy(alpha = 0.45f)
                                    } else {
                                        VelaColors.AccentCyan.copy(alpha = 0.45f)
                                    }
                                )
                            ) {
                                Text(
                                    text = actionLabel,
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = if (model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN) {
                                        VelaColors.DestructiveRed
                                    } else {
                                        VelaColors.AccentCyan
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
    val statusColor = homeStatusColor(model.status)
    val context = LocalContext.current
                val lastScreen = model.lastDisplayLabel?.resolve(context)
    Column(
        modifier = modifier,
        horizontalAlignment = alignment,
        verticalArrangement = Arrangement.spacedBy(7.dp)
    ) {
        Surface(
            color = statusColor.copy(alpha = 0.15f),
            shape = CircleShape,
            border = BorderStroke(0.75.dp, statusColor.copy(alpha = 0.42f))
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
                    text = stringResource(model.statusBadgeLabelRes),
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
            color = VelaColors.TextPrimary,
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
                tint = VelaColors.TextSecondary,
                modifier = Modifier.size(15.dp)
            )
            Text(
                text = if (!lastScreen.isNullOrBlank()) {
                    stringResource(R.string.main_last_screen_format, model.host.osDisplayLabel, lastScreen)
                } else {
                    model.host.osDisplayLabel
                },
                fontSize = 13.5.sp,
                color = VelaColors.TextSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
            Text(
                text = "·",
                fontSize = 13.5.sp,
                color = VelaColors.TextTertiary
            )
            Icon(
                imageVector = VelaIcons.WifiSignal,
                contentDescription = null,
                tint = if (model.isLiveLanOnline) VelaColors.ConnectedGreen else VelaColors.TextTertiary,
                modifier = Modifier.size(15.dp)
            )
            Text(
                text = networkLabel,
                fontSize = 13.5.sp,
                color = VelaColors.TextSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
private fun HostPrimaryActionsRow(
    model: HomeHostCardModel,
    onPrimaryClick: () -> Unit,
    onConfigClick: () -> Unit
) {
    val isRepair = model.primaryAction == HomeHostPrimaryAction.REPAIR_QR_SCAN
    val isOffline = model.primaryAction == HomeHostPrimaryAction.RETRY_CONNECT
    val isLocked = model.primaryAction == HomeHostPrimaryAction.UNLOCK_AND_RESUME
    val context = LocalContext.current
    val primaryLabel = model.resolvePrimaryButtonLabel(context)
    val secondaryLabel = model.resolveSecondaryButtonLabel(context)

    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Surface(
            color = if (isRepair) VelaColors.DestructiveRed else VelaColors.AccentCyan,
            shape = RoundedCornerShape(28.dp),
            border = BorderStroke(
                1.dp,
                if (isRepair) VelaColors.DestructiveRed.copy(alpha = 0.65f) else Color(0x667AF0FA)
            ),
            modifier = Modifier
                .weight(1f)
                .heightIn(min = 56.dp)
                .clip(RoundedCornerShape(28.dp))
                .semantics {
                    contentDescription = primaryLabel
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
                if (isRepair) {
                    Icon(
                        imageVector = VelaIcons.QrCode,
                        contentDescription = null,
                        tint = VelaColors.OledBlack,
                        modifier = Modifier.size(18.dp)
                    )
                    Spacer(Modifier.width(7.dp))
                } else if (isLocked) {
                    Icon(
                        imageVector = VelaIcons.Lock,
                        contentDescription = null,
                        tint = VelaColors.OnAccent,
                        modifier = Modifier.size(18.dp)
                    )
                    Spacer(Modifier.width(7.dp))
                } else if (isOffline) {
                    Icon(
                        imageVector = VelaIcons.Refresh,
                        contentDescription = null,
                        tint = VelaColors.OnAccent,
                        modifier = Modifier.size(18.dp)
                    )
                    Spacer(Modifier.width(7.dp))
                }
                Text(
                    text = primaryLabel,
                    fontSize = 15.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = if (isRepair) VelaColors.OledBlack else VelaColors.OnAccent,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
        }

        if (isOffline || isRepair) {
            Surface(
                color = VelaColors.ElevatedSurface,
                shape = RoundedCornerShape(28.dp),
                border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                modifier = Modifier
                    .heightIn(min = 56.dp)
                    .clip(RoundedCornerShape(28.dp))
                    .semantics {
                        contentDescription = secondaryLabel
                        role = Role.Button
                    }
                    .clickable(onClick = onConfigClick)
            ) {
                Box(
                    modifier = Modifier.padding(horizontal = 16.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Text(
                        text = secondaryLabel,
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        maxLines = 1
                    )
                }
            }
        } else {
            val editHostCd = stringResource(R.string.main_cd_edit_host)
            Surface(
                color = VelaColors.CircleButton,
                shape = CircleShape,
                border = BorderStroke(1.dp, VelaColors.Hairline),
                modifier = Modifier
                    .size(56.dp)
                    .clip(CircleShape)
                    .semantics {
                        contentDescription = editHostCd
                        role = Role.Button
                    }
                    .clickable(onClick = onConfigClick)
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = VelaIcons.MoreHorizontal,
                        contentDescription = null,
                        tint = VelaColors.TextPrimary,
                        modifier = Modifier.size(22.dp)
                    )
                }
            }
        }
    }
}

/**
 * First-30-Seconds Onboarding Hero shown when no computers are paired yet:
 * highlights QR scan as the single primary action, while any mDNS-discovered LAN devices
 * explicitly state "需要扫码配对" (never implying instant unauthenticated connection).
 */
@Composable
private fun FirstRunOnboardingHero(
    isTwoPaneLandscape: Boolean,
    discoveredHosts: List<DiscoveredVelaHost>,
    onScanQrClick: () -> Unit,
    onPastePairingClick: () -> Unit,
    onManualAddClick: () -> Unit,
    onSelectDiscoveredNeedsQr: (DiscoveredVelaHost) -> Unit,
    modifier: Modifier = Modifier
) {
    Column(
        modifier = modifier.verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(16.dp),
        horizontalAlignment = Alignment.CenterHorizontally
    ) {
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(28.dp),
            border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.25f)),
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
                    text = stringResource(R.string.main_empty_hero_title),
                    fontSize = 21.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary,
                    textAlign = TextAlign.Center
                )
                Text(
                    text = stringResource(R.string.main_empty_hero_subtitle),
                    fontSize = 13.5.sp,
                    lineHeight = 20.sp,
                    color = VelaColors.TextSecondary,
                    textAlign = TextAlign.Center
                )
                Spacer(Modifier.height(4.dp))
                val scanPairComputerCd = stringResource(R.string.main_cd_scan_pair_computer)
                Surface(
                    color = VelaColors.AccentCyan,
                    shape = RoundedCornerShape(28.dp),
                    border = BorderStroke(1.dp, Color(0x667AF0FA)),
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(56.dp)
                        .clip(RoundedCornerShape(28.dp))
                        .semantics {
                            contentDescription = scanPairComputerCd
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
                            tint = VelaColors.OnAccent,
                            modifier = Modifier.size(20.dp)
                        )
                        Spacer(Modifier.width(8.dp))
                        Text(
                            text = stringResource(R.string.main_scan_qr_pair),
                            fontSize = 17.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = VelaColors.OnAccent
                        )
                    }
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Surface(
                        color = VelaColors.ElevatedSurface,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
                        modifier = Modifier
                            .weight(1f)
                            .height(48.dp)
                            .clip(RoundedCornerShape(16.dp))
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
                                tint = VelaColors.TextPrimary,
                                modifier = Modifier.size(16.dp)
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = stringResource(R.string.main_paste_pairing_code),
                                fontSize = 13.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                        }
                    }
                    Surface(
                        color = VelaColors.ElevatedSurface,
                        shape = RoundedCornerShape(16.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline),
                        modifier = Modifier
                            .weight(1f)
                            .height(48.dp)
                            .clip(RoundedCornerShape(16.dp))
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
                                tint = VelaColors.TextPrimary,
                                modifier = Modifier.size(16.dp)
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = stringResource(R.string.main_manual_input),
                                fontSize = 13.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                        }
                    }
                }
            }
        }

        if (discoveredHosts.isNotEmpty()) {
            DiscoveredHostsSection(
                hosts = discoveredHosts,
                title = stringResource(R.string.main_lan_discovered_requires_qr_title),
                showRequiresPairBadge = true,
                onSelectHost = onSelectDiscoveredNeedsQr
            )
        }
    }
}

@Composable
private fun CircularIconButton(
    icon: ImageVector,
    contentDescription: String,
    showBadgeDot: Boolean = false,
    onClick: () -> Unit
) {
    Box(
        modifier = Modifier
            .sizeIn(minWidth = 48.dp, minHeight = 48.dp)
            .semantics {
                this.contentDescription = contentDescription
                role = Role.Button
            }
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center
    ) {
        Box(modifier = Modifier.size(42.dp)) {
            Surface(
                color = VelaColors.CircleButton,
                shape = CircleShape,
                border = BorderStroke(1.dp, VelaColors.Hairline),
                modifier = Modifier.fillMaxSize()
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        imageVector = icon,
                        contentDescription = null,
                        tint = VelaColors.TextPrimary,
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
                        .background(VelaColors.AccentBlue, CircleShape)
                        .border(1.5.dp, VelaColors.OledBlack, CircleShape)
                )
            }
        }
    }
}

@Composable
private fun DiscoveredHostsSection(
    hosts: List<DiscoveredVelaHost>,
    title: String = stringResource(R.string.main_lan_discovered_title),
    showRequiresPairBadge: Boolean = false,
    onSelectHost: (DiscoveredVelaHost) -> Unit
) {
    Surface(
        color = VelaColors.CardSurface,
        shape = RoundedCornerShape(16.dp),
        border = BorderStroke(1.dp, VelaColors.Hairline),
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
                        .background(VelaColors.AccentCyan, CircleShape)
                )
                Text(
                    text = title,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextSecondary
                )
            }
            hosts.forEach { host ->
                Surface(
                    color = VelaColors.ElevatedSurface,
                    shape = RoundedCornerShape(12.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 52.dp)
                        .clip(RoundedCornerShape(12.dp))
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
                                color = VelaColors.TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                            Text(
                                text = if (showRequiresPairBadge) {
                                    "${host.lanIp} · ${stringResource(HomeHostHierarchy.DISCOVERED_REQUIRES_QR_LABEL_RES)}"
                                } else {
                                    host.lanIp
                                },
                                fontSize = 12.sp,
                                color = VelaColors.TextSecondary,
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
                                    color = VelaColors.AccentCyan.copy(alpha = 0.14f),
                                    shape = CircleShape,
                                    border = BorderStroke(1.dp, VelaColors.AccentCyan.copy(alpha = 0.35f))
                                ) {
                                    Text(
                                        text = "Tailscale",
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = VelaColors.AccentCyan,
                                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                                    )
                                }
                            }
                            if (showRequiresPairBadge) {
                                Surface(
                                    color = VelaColors.WarningAmber.copy(alpha = 0.16f),
                                    shape = CircleShape,
                                    border = BorderStroke(1.dp, VelaColors.WarningAmber.copy(alpha = 0.45f))
                                ) {
                                    Text(
                                        text = stringResource(HomeHostHierarchy.DISCOVERED_REQUIRES_QR_LABEL_RES),
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = VelaColors.WarningAmber,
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
    Column(
        modifier = Modifier
            .fillMaxHeight()
            .aspectRatio(0.74f)
            .clip(RoundedCornerShape(18.dp))
            .background(Color(0xFF0C0D10))
            .border(1.dp, VelaColors.HairlineStrong, RoundedCornerShape(18.dp))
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
                text = stringResource(R.string.main_preview_ready),
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = VelaColors.TextSecondary,
                textAlign = TextAlign.Center,
                maxLines = 1
            )
            Text(
                text = stringResource(R.string.main_preview_placeholder),
                fontSize = 11.sp,
                color = VelaColors.TextTertiary,
                textAlign = TextAlign.Center,
                maxLines = 1
            )
        }
        Box(
            modifier = Modifier
                .align(Alignment.CenterHorizontally)
                .width(72.dp)
                .height(5.dp)
                .background(VelaColors.Hairline, RoundedCornerShape(3.dp))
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
    OutlinedTextField(
        value = value,
        onValueChange = onValueChange,
        label = { Text(label, fontSize = 13.sp) },
        placeholder = { Text(placeholder, color = VelaColors.TextTertiary, fontSize = 14.sp) },
        singleLine = true,
        shape = RoundedCornerShape(14.dp),
        colors = OutlinedTextFieldDefaults.colors(
            focusedBorderColor = VelaColors.AccentBlue,
            unfocusedBorderColor = VelaColors.Hairline,
            focusedContainerColor = VelaColors.CardSurface,
            unfocusedContainerColor = VelaColors.CardSurface,
            focusedTextColor = VelaColors.TextPrimary,
            unfocusedTextColor = VelaColors.TextPrimary
        ),
        modifier = Modifier.fillMaxWidth()
    )
}
