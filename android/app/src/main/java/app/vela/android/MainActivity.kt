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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import app.vela.android.prefs.DisplayZoomPreset
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.security.VelaCredentialVault
import app.vela.android.transport.DiscoveredVelaHost
import app.vela.android.transport.VelaMdnsBrowser
import app.vela.android.transport.VelaPairingPayload
import app.vela.android.transport.detectLanIpRefresh
import app.vela.android.ui.VelaBrandMark
import app.vela.android.ui.VelaColors
import app.vela.android.ui.VelaIcons
import app.vela.android.ui.VelaLoveGeminiColophon
import app.vela.android.ui.VelaQrScannerOverlay
import app.vela.android.ui.VelaTheme
import app.vela.android.ui.applyVelaEdgeToEdge
import app.vela.android.update.VelaAndroidRelease
import app.vela.android.update.VelaUpdateChannel
import app.vela.android.update.VelaUpdateChecker
import kotlinx.coroutines.launch
import java.io.File

class MainActivity : FragmentActivity() {
    private var previewRefreshNonce by mutableIntStateOf(0)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        applyVelaEdgeToEdge()
        val prefs = getSharedPreferences("vela_hosts", Context.MODE_PRIVATE)

        setContent {
            val previewBitmap = remember(previewRefreshNonce) {
                loadPreviewSnapshot()
            }
            VelaTheme {
                VelaHomeScreen(
                    initialName = prefs.getString("name", "My Mac") ?: "My Mac",
                    initialLanIp = prefs.getString("lan_ip", "") ?: "",
                    initialRemoteIp = prefs.getString("remote_ip", "") ?: "",
                    initialPort = prefs.getString("port", "47890") ?: "47890",
                    initialFingerprint = prefs.getString("fingerprint", "") ?: "",
                    initialP2pEndpointId = prefs.getString("p2p_endpoint_id", "") ?: "",
                    previewBitmap = previewBitmap,
                    onSaveConfig = { name, lanIp, remoteIp, port, fp, p2pId ->
                        saveHostPrefs(prefs, name, lanIp, remoteIp, port, fp, p2pId)
                    },
                    onConnect = { name, lanIp, remoteIp, port, fp, p2pId ->
                        saveHostPrefs(prefs, name, lanIp, remoteIp, port, fp, p2pId)
                        val intent = Intent(this, SessionActivity::class.java).apply {
                            putExtra("name", name.trim().ifEmpty { "My Mac" })
                            putExtra("lan_ip", lanIp.trim())
                            putExtra("remote_ip", remoteIp.trim())
                            putExtra("port", port.trim().toIntOrNull() ?: 47890)
                            putExtra("fingerprint", fp.trim())
                            putExtra("p2p_endpoint_id", p2pId.trim())
                        }
                        startActivity(intent)
                    }
                )
            }
        }
    }

    override fun onResume() {
        super.onResume()
        previewRefreshNonce++
    }

    private fun saveHostPrefs(
        prefs: android.content.SharedPreferences,
        name: String,
        lanIp: String,
        remoteIp: String,
        port: String,
        fp: String,
        p2pEndpointId: String
    ) {
        prefs.edit()
            .putString("name", name.trim())
            .putString("lan_ip", lanIp.trim())
            .putString("remote_ip", remoteIp.trim())
            .putString("port", port.trim().ifEmpty { "47890" })
            .putString("fingerprint", fp.trim())
            .putString("p2p_endpoint_id", p2pEndpointId.trim())
            .apply()
    }

    private fun loadPreviewSnapshot(): ImageBitmap? {
        return try {
            val file = File(filesDir, PREVIEW_SNAPSHOT_FILENAME)
            if (!file.exists() || file.length() <= 0L) return null
            BitmapFactory.decodeFile(file.absolutePath)?.asImageBitmap()
        } catch (_: Throwable) {
            null
        }
    }

    companion object {
        const val PREVIEW_SNAPSHOT_FILENAME = "last_preview.jpg"
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun VelaHomeScreen(
    initialName: String,
    initialLanIp: String,
    initialRemoteIp: String,
    initialPort: String,
    initialFingerprint: String,
    initialP2pEndpointId: String,
    previewBitmap: ImageBitmap?,
    onSaveConfig: (String, String, String, String, String, String) -> Unit,
    onConnect: (String, String, String, String, String, String) -> Unit
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val coroutineScope = rememberCoroutineScope()
    var name by remember { mutableStateOf(initialName) }
    var lanIp by remember { mutableStateOf(initialLanIp) }
    var remoteIp by remember { mutableStateOf(initialRemoteIp) }
    var port by remember { mutableStateOf(initialPort) }
    var fingerprint by remember { mutableStateOf(initialFingerprint) }
    var p2pEndpointId by remember { mutableStateOf(initialP2pEndpointId) }

    var zoomPreset by remember { mutableStateOf(VelaAppPrefs.loadDisplayZoomPreset(context)) }
    var defaultDirectTouch by remember { mutableStateOf(VelaAppPrefs.loadDefaultDirectTouch(context)) }
    var autoShowKeyboard by remember { mutableStateOf(VelaAppPrefs.loadAutoShowKeyboard(context)) }
    var remoteAudioEnabled by remember { mutableStateOf(VelaAppPrefs.isRemoteAudioEnabled(context)) }
    var clipboardSyncEnabled by remember { mutableStateOf(VelaAppPrefs.isClipboardSyncEnabled(context)) }
    var p2pEnabled by remember { mutableStateOf(VelaAppPrefs.isP2pEnabled(context)) }
    var customRelayUrl by remember { mutableStateOf(VelaAppPrefs.getCustomRelayUrl(context)) }
    var showAdvancedNetwork by remember { mutableStateOf(false) }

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

    // Silently refresh saved host LAN IP when mDNS discovers a matching certificate fingerprint
    LaunchedEffect(discoveredHosts, fingerprint, lanIp) {
        val match = detectLanIpRefresh(
            savedFingerprint = fingerprint,
            currentLanIp = lanIp,
            discoveredHosts = discoveredHosts
        )
        if (match != null) {
            lanIp = match.lanIp
            onSaveConfig(name, match.lanIp, remoteIp, port, fingerprint, p2pEndpointId)
        }
    }

    // R1.4: Update channel & 24h throttled background check (zero startup hot-path blocking)
    var updateChannel by remember {
        mutableStateOf(VelaUpdateChannel.fromKey(VelaAppPrefs.loadUpdateChannelKey(context)))
    }
    var availableRelease by remember { mutableStateOf<VelaAndroidRelease?>(null) }
    var isCheckingUpdate by remember { mutableStateOf(false) }
    var updateStatusMessage by remember { mutableStateOf<String?>(null) }
    var updateStatusIsError by remember { mutableStateOf(false) }
    var isDownloadingUpdate by remember { mutableStateOf(false) }
    var downloadProgress by remember { mutableFloatStateOf(0f) }
    var downloadedApk by remember { mutableStateOf<File?>(null) }

    LaunchedEffect(Unit) {
        if (VelaAppPrefs.shouldRunBackgroundUpdateCheck(context)) {
            val result = VelaUpdateChecker.checkForUpdate(
                channel = updateChannel,
                currentVersion = BuildConfig.VERSION_NAME,
                currentVersionCode = BuildConfig.VERSION_CODE
            )
            result.onSuccess { release ->
                VelaAppPrefs.saveLastUpdateCheckMs(context, System.currentTimeMillis())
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

    fun downloadUpdate(release: VelaAndroidRelease) {
        if (isDownloadingUpdate) return
        isDownloadingUpdate = true
        downloadProgress = 0f
        updateStatusMessage = "正在下载 v${release.version} 并校验 SHA-256…"
        updateStatusIsError = false
        coroutineScope.launch {
            try {
                val apkFile = VelaUpdateChecker.downloadAndVerifyApk(
                    context = context,
                    release = release,
                    onProgress = { progress -> downloadProgress = progress }
                )
                downloadedApk = apkFile
                updateStatusMessage = "校验通过，点击安装更新"
                updateStatusIsError = false
            } catch (t: Throwable) {
                downloadedApk = null
                updateStatusMessage = t.message ?: "下载或校验失败"
                updateStatusIsError = true
            } finally {
                isDownloadingUpdate = false
            }
        }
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

    val hasAnyEndpoint = lanIp.isNotBlank() || remoteIp.isNotBlank() || p2pEndpointId.isNotBlank()
    var showConfigSheet by remember { mutableStateOf(false) }
    var showSettingsSheet by remember { mutableStateOf(false) }
    var showQrScanner by remember { mutableStateOf(false) }
    var sheetFeedback by remember { mutableStateOf<Pair<String, Boolean>?>(null) }

    val vaultHostKey = remember(fingerprint, lanIp, remoteIp, name) {
        VelaCredentialVault.resolveHostKey(fingerprint, lanIp, remoteIp, name)
    }
    var hasSavedBiometric by remember { mutableStateOf(false) }
    LaunchedEffect(showConfigSheet, vaultHostKey) {
        if (showConfigSheet) {
            hasSavedBiometric = VelaCredentialVault.hasSavedCredential(context, vaultHostKey)
        }
    }

    fun applyDiscoveredHost(host: DiscoveredVelaHost, saveImmediately: Boolean) {
        val resolvedName = host.hostName.ifBlank { name.ifBlank { "My Mac" } }
        val resolvedPort = host.port.toString()
        val resolvedFp = when {
            host.fullFingerprint.isNotBlank() -> host.fullFingerprint
            host.matchesSavedFingerprint(fingerprint) -> fingerprint
            else -> ""
        }
        name = resolvedName
        lanIp = host.lanIp
        remoteIp = host.tailscaleIp
        port = resolvedPort
        fingerprint = resolvedFp
        if (saveImmediately) {
            onSaveConfig(resolvedName, host.lanIp, host.tailscaleIp, resolvedPort, resolvedFp, p2pEndpointId)
        }
    }

    fun applyPairingPayload(payload: VelaPairingPayload, autoConnect: Boolean) {
        val resolvedName = payload.name.ifBlank { name.ifBlank { "My Mac" } }
        val resolvedPort = payload.port.toString()
        name = resolvedName
        lanIp = payload.lanIp
        remoteIp = payload.tailscaleIp
        port = resolvedPort
        fingerprint = payload.fingerprint
        p2pEndpointId = payload.p2pEndpointId
        onSaveConfig(
            resolvedName,
            payload.lanIp,
            payload.tailscaleIp,
            resolvedPort,
            payload.fingerprint,
            payload.p2pEndpointId
        )
        if (autoConnect) {
            showQrScanner = false
            showConfigSheet = false
            onConnect(
                resolvedName,
                payload.lanIp,
                payload.tailscaleIp,
                resolvedPort,
                payload.fingerprint,
                payload.p2pEndpointId
            )
        }
    }

    fun pastePairingFromClipboard(): Boolean {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val raw = cm?.primaryClip
            ?.takeIf { it.itemCount > 0 }
            ?.getItemAt(0)
            ?.coerceToText(context)
            ?.toString()
            .orEmpty()
        val parsed = VelaPairingPayload.parse(raw)
        return if (parsed != null) {
            applyPairingPayload(parsed, autoConnect = false)
            sheetFeedback = "已解析配对码并自动填入" to false
            true
        } else {
            sheetFeedback = "剪贴板中未找到有效的配对码" to true
            false
        }
    }

    val networkLabel = remember(lanIp, remoteIp, p2pEndpointId) {
        when {
            lanIp.isNotBlank() && remoteIp.isNotBlank() && p2pEndpointId.isNotBlank() -> "局域网 · 远程 · P2P"
            lanIp.isNotBlank() && remoteIp.isNotBlank() -> "局域网 · 远程"
            lanIp.isNotBlank() && p2pEndpointId.isNotBlank() -> "局域网 · P2P"
            lanIp.isNotBlank() -> "局域网 · $lanIp"
            remoteIp.isNotBlank() && p2pEndpointId.isNotBlank() -> "远程 · P2P"
            remoteIp.isNotBlank() -> "远程 · $remoteIp"
            p2pEndpointId.isNotBlank() -> "P2P · ${p2pEndpointId.take(10)}…"
            else -> "未配置连接地址"
        }
    }

    val onPrimaryAction: () -> Unit = {
        if (hasAnyEndpoint) onConnect(name, lanIp, remoteIp, port, fingerprint, p2pEndpointId)
        else {
            sheetFeedback = null
            showConfigSheet = true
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
                    contentDescription = "设置",
                    showBadgeDot = availableRelease != null,
                    onClick = { showSettingsSheet = true }
                )
                Row(
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    CircularIconButton(
                        icon = VelaIcons.QrCode,
                        contentDescription = "扫码配对",
                        onClick = { showQrScanner = true }
                    )
                    CircularIconButton(
                        icon = VelaIcons.Plus,
                        contentDescription = "配置主机",
                        onClick = {
                            sheetFeedback = null
                            showConfigSheet = true
                        }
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
                    text = "电脑",
                    fontSize = 34.sp,
                    fontWeight = FontWeight.Bold,
                    color = VelaColors.TextPrimary,
                    letterSpacing = (-0.5).sp
                )
            }

            Spacer(Modifier.height(if (isTwoPaneLandscape) 18.dp else 22.dp))

            if (isTwoPaneLandscape) {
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
                        onClick = onPrimaryAction,
                        modifier = Modifier
                            .weight(0.55f)
                            .fillMaxHeight(0.84f)
                            .heightIn(min = 240.dp, max = 440.dp)
                    )
                    Column(
                        modifier = Modifier.weight(0.45f),
                        verticalArrangement = Arrangement.spacedBy(22.dp),
                        horizontalAlignment = Alignment.Start
                    ) {
                        HostIdentityBlock(
                            hostName = name,
                            networkLabel = networkLabel,
                            hasAnyEndpoint = hasAnyEndpoint,
                            alignment = Alignment.Start
                        )
                        HostPrimaryActionsRow(
                            hasAnyEndpoint = hasAnyEndpoint,
                            onConnectClick = onPrimaryAction,
                            onConfigClick = {
                                sheetFeedback = null
                                showConfigSheet = true
                            }
                        )
                        if (!hasAnyEndpoint && discoveredHosts.isNotEmpty()) {
                            DiscoveredHostsSection(
                                hosts = discoveredHosts,
                                onSelectHost = { host ->
                                    applyDiscoveredHost(host, saveImmediately = true)
                                }
                            )
                        }
                    }
                }
            } else {
                // Centered single-column hero for Phone & Portrait Tablet
                HostPreviewCard(
                    previewBitmap = previewBitmap,
                    onClick = onPrimaryAction,
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f, fill = false)
                        .heightIn(min = 260.dp, max = 380.dp)
                )

                Spacer(Modifier.height(24.dp))

                HostIdentityBlock(
                    hostName = name,
                    networkLabel = networkLabel,
                    hasAnyEndpoint = hasAnyEndpoint,
                    alignment = Alignment.CenterHorizontally,
                    modifier = Modifier.fillMaxWidth()
                )

                Spacer(Modifier.height(26.dp))

                HostPrimaryActionsRow(
                    hasAnyEndpoint = hasAnyEndpoint,
                    onConnectClick = onPrimaryAction,
                    onConfigClick = {
                        sheetFeedback = null
                        showConfigSheet = true
                    }
                )

                if (!hasAnyEndpoint && discoveredHosts.isNotEmpty()) {
                    Spacer(Modifier.height(16.dp))
                    DiscoveredHostsSection(
                        hosts = discoveredHosts,
                        onSelectHost = { host ->
                            applyDiscoveredHost(host, saveImmediately = true)
                        }
                    )
                }

                Spacer(Modifier.weight(1f, fill = true))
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
                    text = "主机连接配置",
                    fontSize = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Text(
                    text = "扫码或填写 Mac 连接地址，支持局域网与远程自动择优。",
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
                                text = "扫码配对",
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
                                text = "粘贴配对码",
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
                        onSelectHost = { host ->
                            applyDiscoveredHost(host, saveImmediately = false)
                            sheetFeedback = "已自动填入局域网发现的 ${host.hostName}" to false
                        }
                    )
                }

                VelaSheetField(
                    value = name,
                    onValueChange = { name = it },
                    label = "Mac 名称",
                    placeholder = "例如 MacBook Pro"
                )
                VelaSheetField(
                    value = lanIp,
                    onValueChange = { lanIp = it },
                    label = "局域网 IP",
                    placeholder = "例如 192.168.1.100"
                )
                VelaSheetField(
                    value = remoteIp,
                    onValueChange = { remoteIp = it },
                    label = "远程 / Tailscale IP",
                    placeholder = "例如 100.64.x.x"
                )
                VelaSheetField(
                    value = port,
                    onValueChange = { port = it },
                    label = "端口",
                    placeholder = "47890"
                )
                VelaSheetField(
                    value = fingerprint,
                    onValueChange = { fingerprint = it },
                    label = "安全指纹（首次留空自动绑定）",
                    placeholder = "64 位十六进制指纹"
                )
                VelaSheetField(
                    value = p2pEndpointId,
                    onValueChange = { p2pEndpointId = it },
                    label = "P2P 节点 ID（可选，扫码自动填入）",
                    placeholder = "用于无公网 IP 时的 P2P 打洞兜底"
                )

                if (fingerprint.isNotBlank() || hasSavedBiometric) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        if (fingerprint.isNotBlank()) {
                            TextButton(
                                onClick = { fingerprint = "" },
                                contentPadding = PaddingValues(horizontal = 4.dp, vertical = 0.dp)
                            ) {
                                Text("清除已保存指纹", color = VelaColors.DestructiveRed, fontSize = 13.sp)
                            }
                        }
                        if (hasSavedBiometric) {
                            TextButton(
                                onClick = {
                                    VelaCredentialVault.clearCredential(context, vaultHostKey)
                                    hasSavedBiometric = false
                                    sheetFeedback = "已清除已保存的解锁密码" to false
                                },
                                contentPadding = PaddingValues(horizontal = 4.dp, vertical = 0.dp)
                            ) {
                                Text("清除已保存的解锁密码", color = VelaColors.DestructiveRed, fontSize = 13.sp)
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
                            onSaveConfig(name, lanIp, remoteIp, port, fingerprint, p2pEndpointId)
                            showConfigSheet = false
                        },
                        shape = RoundedCornerShape(24.dp),
                        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                        modifier = Modifier
                            .weight(1f)
                            .height(48.dp)
                    ) {
                        Text("仅保存", color = VelaColors.TextPrimary)
                    }
                    Button(
                        onClick = {
                            showConfigSheet = false
                            if (lanIp.isNotBlank() || remoteIp.isNotBlank() || p2pEndpointId.isNotBlank()) {
                                onConnect(name, lanIp, remoteIp, port, fingerprint, p2pEndpointId)
                            } else {
                                onSaveConfig(name, lanIp, remoteIp, port, fingerprint, p2pEndpointId)
                            }
                        },
                        colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentBlue),
                        shape = RoundedCornerShape(24.dp),
                        modifier = Modifier
                            .weight(1.3f)
                            .height(48.dp)
                    ) {
                        Text("保存并连接", fontWeight = FontWeight.SemiBold, color = Color.White)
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
                    text = "设置",
                    fontSize = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )

                // 1. 副屏字号 — 3-pill segmented selector
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = "副屏字号",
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
                        text = "默认操控",
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextSecondary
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
                            text = "点击输入框自动弹键盘",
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
                                checkedThumbColor = Color.White,
                                checkedTrackColor = VelaColors.AccentBlue,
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
                                text = "远程音频（默认开启）",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = "会话中手机音量键可直接调节远程播放音量",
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
                                checkedThumbColor = Color.White,
                                checkedTrackColor = VelaColors.AccentBlue,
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
                                text = "双向剪贴板同步",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary
                            )
                            Text(
                                text = "仅在会话连接期间自动同步文本与图片",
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
                                checkedThumbColor = Color.White,
                                checkedTrackColor = VelaColors.AccentBlue,
                                uncheckedThumbColor = VelaColors.TextSecondary,
                                uncheckedTrackColor = VelaColors.ElevatedSurface,
                                uncheckedBorderColor = VelaColors.HairlineStrong
                            )
                        )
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
                                    text = "网络与 P2P 打洞（高级）",
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary
                                )
                                Text(
                                    text = if (p2pEnabled) {
                                        if (customRelayUrl.isBlank()) "P2P 已开启 · 自动全球中继" else "P2P 已开启 · 自定义中继"
                                    } else {
                                        "仅使用局域网与 Tailscale 直连"
                                    },
                                    fontSize = 12.sp,
                                    color = VelaColors.TextSecondary
                                )
                            }
                            Icon(
                                imageVector = if (showAdvancedNetwork) VelaIcons.ChevronDown else VelaIcons.ChevronRight,
                                contentDescription = if (showAdvancedNetwork) "收起高级网络设置" else "展开高级网络设置",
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
                                            color = VelaColors.TextPrimary
                                        )
                                        Text(
                                            text = "不占 VPN 槽位，可与 FlClash / Tailscale 共存",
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
                                    label = "自定义 Relay 中继地址（可选）",
                                    placeholder = "留空使用自动全球中继"
                                )
                            }
                        }
                    }
                }

                // 4. 版本与更新 — Channel selector, check, verified APK download & install
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "版本与更新",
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
                                            "发现新版本 v${release.version}"
                                        } else {
                                            "当前版本 v${BuildConfig.VERSION_NAME}"
                                        },
                                        fontSize = 14.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = VelaColors.TextPrimary
                                    )
                                    val subText = updateStatusMessage ?: if (release != null) {
                                        release.notes.ifBlank { "包含体验优化与问题修复" }
                                    } else {
                                        "来源：GitHub Releases (${updateChannel.label})"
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
                                            Text("安装更新", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
                                        }
                                    }
                                    release != null -> {
                                        Button(
                                            onClick = { downloadUpdate(release) },
                                            colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentBlue),
                                            shape = RoundedCornerShape(16.dp),
                                            contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
                                            modifier = Modifier.height(34.dp)
                                        ) {
                                            Text("下载更新", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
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
                                                Text("检查中…", fontSize = 12.sp, color = VelaColors.TextPrimary)
                                            } else {
                                                Text("检查更新", fontSize = 12.sp, color = VelaColors.TextPrimary)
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
                }

                // 5. Quiet minimal footer with Vela Origami Sail mark + version + Lumen-style colophon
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
                            color = if (isSelected) Color.White else VelaColors.TextSecondary,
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
                .padding(vertical = 22.dp, horizontal = 24.dp),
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
                        contentDescription = "上次会话画面预览",
                        contentScale = ContentScale.Crop,
                        modifier = Modifier.fillMaxSize()
                    )
                }
            } else {
                MinimalMacWorkspacePlaceholder()
            }
        }
    }
}

@Composable
private fun HostIdentityBlock(
    hostName: String,
    networkLabel: String,
    hasAnyEndpoint: Boolean,
    alignment: Alignment.Horizontal,
    modifier: Modifier = Modifier
) {
    Column(
        modifier = modifier,
        horizontalAlignment = alignment,
        verticalArrangement = Arrangement.spacedBy(6.dp)
    ) {
        Text(
            text = hostName.ifBlank { "My Mac" },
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
                text = "Mac",
                fontSize = 14.sp,
                color = VelaColors.TextSecondary
            )
            Text(
                text = "·",
                fontSize = 14.sp,
                color = VelaColors.TextTertiary
            )
            Icon(
                imageVector = VelaIcons.WifiSignal,
                contentDescription = null,
                tint = if (hasAnyEndpoint) VelaColors.ConnectedGreen else VelaColors.TextTertiary,
                modifier = Modifier.size(15.dp)
            )
            Text(
                text = networkLabel,
                fontSize = 14.sp,
                color = VelaColors.TextSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
private fun HostPrimaryActionsRow(
    hasAnyEndpoint: Boolean,
    onConnectClick: () -> Unit,
    onConfigClick: () -> Unit
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Surface(
            color = if (hasAnyEndpoint) VelaColors.PrimaryPillButton else VelaColors.AccentBlue,
            shape = RoundedCornerShape(28.dp),
            border = BorderStroke(1.dp, VelaColors.HairlineStrong),
            modifier = Modifier
                .weight(1f)
                .height(56.dp)
                .clip(RoundedCornerShape(28.dp))
                .clickable(onClick = onConnectClick)
        ) {
            Box(contentAlignment = Alignment.Center) {
                Text(
                    text = if (hasAnyEndpoint) "连接" else "配置 Mac 地址",
                    fontSize = 17.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
            }
        }

        Surface(
            color = VelaColors.CircleButton,
            shape = CircleShape,
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier
                .size(56.dp)
                .clip(CircleShape)
                .clickable(onClick = onConfigClick)
        ) {
            Box(contentAlignment = Alignment.Center) {
                Icon(
                    imageVector = VelaIcons.MoreHorizontal,
                    contentDescription = "编辑主机配置",
                    tint = VelaColors.TextPrimary,
                    modifier = Modifier.size(22.dp)
                )
            }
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
    Box(modifier = Modifier.size(44.dp)) {
        Surface(
            color = VelaColors.CircleButton,
            shape = CircleShape,
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier
                .fillMaxSize()
                .clip(CircleShape)
                .clickable(onClick = onClick)
        ) {
            Box(contentAlignment = Alignment.Center) {
                Icon(
                    imageVector = icon,
                    contentDescription = contentDescription,
                    tint = VelaColors.TextPrimary,
                    modifier = Modifier.size(20.dp)
                )
            }
        }
        if (showBadgeDot) {
            Box(
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(top = 2.dp, end = 2.dp)
                    .size(9.dp)
                    .background(VelaColors.AccentBlue, CircleShape)
                    .border(1.5.dp, VelaColors.OledBlack, CircleShape)
            )
        }
    }
}

@Composable
private fun DiscoveredHostsSection(
    hosts: List<DiscoveredVelaHost>,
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
                        .background(VelaColors.ConnectedGreen, CircleShape)
                )
                Text(
                    text = "局域网发现的电脑",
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
                                text = host.lanIp,
                                fontSize = 12.sp,
                                color = VelaColors.TextSecondary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                        if (host.tailscaleIp.isNotBlank()) {
                            Surface(
                                color = VelaColors.AccentBlue.copy(alpha = 0.16f),
                                shape = CircleShape,
                                border = BorderStroke(1.dp, VelaColors.AccentBlue.copy(alpha = 0.35f))
                            ) {
                                Text(
                                    text = "Tailscale",
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.AccentBlue,
                                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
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
                text = "副屏就绪",
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = VelaColors.TextSecondary,
                textAlign = TextAlign.Center,
                maxLines = 1
            )
            Text(
                text = "连接后显示桌面预览",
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
