package app.vela.android

import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Outline
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.view.Gravity
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewOutlineProvider
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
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
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import app.vela.android.input.TouchpadGestureEngine
import app.vela.android.input.VelaImeProxyView
import app.vela.android.transport.VelaNativeCallback
import app.vela.android.transport.VelaNativeClient
import app.vela.android.ui.VelaColors
import app.vela.android.ui.VelaIcons
import app.vela.android.ui.VelaTheme
import app.vela.android.ui.applyVelaImmersiveFullscreen
import app.vela.android.video.FrameSurfacePresenter
import app.vela.android.video.VideoViewportRect
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream

data class MacWindowItem(
    val windowId: Int,
    val appName: String,
    val title: String,
    val displayIndex: Int,
    val onVirtual: Boolean
)

class SessionActivity : ComponentActivity(), VelaNativeCallback {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val client = VelaNativeClient()
    private var presenter: FrameSurfacePresenter? = null
    private var gestureEngine: TouchpadGestureEngine? = null
    private var imeProxyView: VelaImeProxyView? = null
    private var speechRecognizer: SpeechRecognizer? = null

    private var videoRootContainer: FrameLayout? = null
    private var videoSurfaceView: SurfaceView? = null
    private var videoStillOverlay: ImageView? = null
    private var remoteVideoWidth: Int = 0
    private var remoteVideoHeight: Int = 0
    @Volatile
    private var currentViewportRect: VideoViewportRect = VideoViewportRect(0, 0, 0, 0)

    private var statusText by mutableStateOf("正在通过 QUIC 并发连接…")
    private var lastError by mutableStateOf("")
    private var connectedAddr by mutableStateOf("")
    private var isConnected by mutableStateOf(false)
    private var statsResolutionMode by mutableStateOf("")
    private var statsBadge by mutableStateOf("")
    private var transientToast by mutableStateOf<String?>(null)
    private var toastHideRunnable: Runnable? = null

    private var composingPreview by mutableStateOf("")
    private var dockExpanded by mutableStateOf(true)
    private var showShortcutStrip by mutableStateOf(false)
    private var directTouchMode by mutableStateOf(false)
    private var orientationLocked by mutableStateOf(false)
    private var isPortrait by mutableStateOf(true)

    // Focus-Borrow confirmation notice (shown when Mac physical HID is active <1.5s)
    private var focusNotice by mutableStateOf<Triple<String, Float, Float>?>(null)

    // Bottom sheets: Window Pull/Return, More/Telemetry, and AX Semantic Reader
    private var showWindowsSheet by mutableStateOf(false)
    private var showMoreSheet by mutableStateOf(false)
    private var windowsList by mutableStateOf<List<MacWindowItem>>(emptyList())
    private var axReaderContent by mutableStateOf<Pair<String, String>?>(null)

    // Voice preview capsule (physical-level terminal safety: never auto-Enter!)
    private var voiceCapsuleText by mutableStateOf<String?>(null)
    private var isListeningVoice by mutableStateOf(false)

    private var orientationDebounce: Runnable? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        applyVelaImmersiveFullscreen()
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            window.colorMode = android.content.pm.ActivityInfo.COLOR_MODE_WIDE_COLOR_GAMUT
        }

        isPortrait = resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT

        val lanIp = intent.getStringExtra("lan_ip").orEmpty()
        val remoteIp = intent.getStringExtra("remote_ip").orEmpty()
        val port = intent.getIntExtra("port", 47890)
        val pinnedFp = intent.getStringExtra("fingerprint").orEmpty()

        val candidates = buildList {
            if (lanIp.isNotBlank()) add("$lanIp:$port")
            if (remoteIp.isNotBlank() && remoteIp != lanIp) add("$remoteIp:$port")
        }

        setContent {
            val scope = rememberCoroutineScope()
            LaunchedEffect(Unit) {
                scope.launch(Dispatchers.IO) {
                    lastError = ""
                    val ok = client.connect(candidates, pinnedFp, this@SessionActivity)
                    if (!ok) {
                        mainHandler.post {
                            if (lastError.isEmpty()) {
                                statusText = "连接失败：请确认 Mac 已运行 vela-host (UDP $port)"
                            }
                        }
                    }
                }
            }

            VelaTheme {
                SessionRootUi()
            }
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            applyVelaImmersiveFullscreen()
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applyVelaImmersiveFullscreen()
        val nowPortrait = newConfig.orientation == Configuration.ORIENTATION_PORTRAIT
        if (nowPortrait == isPortrait) return
        isPortrait = nowPortrait
        if (orientationLocked) return

        // 500ms debounce so accidental phone tilts don't flap Mac VirtualDisplay orientation.
        orientationDebounce?.let { mainHandler.removeCallbacks(it) }
        val task = Runnable {
            val (targetW, targetH) = currentTargetDisplaySize()
            client.sendOrientation(nowPortrait, targetW, targetH, 2)
            showToast(if (nowPortrait) "已切换竖屏 HiDPI" else "已切换横屏 HiDPI")
        }
        orientationDebounce = task
        mainHandler.postDelayed(task, 500L)
    }

    private fun showToast(message: String, durationMs: Long = 2200L) {
        toastHideRunnable?.let { mainHandler.removeCallbacks(it) }
        transientToast = message
        val hide = Runnable { transientToast = null }
        toastHideRunnable = hide
        mainHandler.postDelayed(hide, durationMs)
    }

    private fun currentTargetDisplaySize(): Pair<Int, Int> {
        val root = videoRootContainer
        if (root != null && root.width > 0 && root.height > 0) {
            return root.width to root.height
        }
        val dm = resources.displayMetrics
        return dm.widthPixels to dm.heightPixels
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
    }

    private fun applyViewportLayout(view: View?, rect: VideoViewportRect) {
        val v = view ?: return
        val lp = v.layoutParams as? FrameLayout.LayoutParams
        if (lp == null || lp.width != rect.width || lp.height != rect.height || lp.gravity != Gravity.CENTER) {
            v.layoutParams = FrameLayout.LayoutParams(rect.width, rect.height, Gravity.CENTER)
        }
    }

    private fun savePreviewThumbnailAsync(src: Bitmap) {
        try {
            val maxSide = 540
            val scale = minOf(1f, maxSide.toFloat() / maxOf(src.width, src.height).coerceAtLeast(1))
            val outW = (src.width * scale).toInt().coerceAtLeast(1)
            val outH = (src.height * scale).toInt().coerceAtLeast(1)
            val scaled = if (scale < 0.99f) Bitmap.createScaledBitmap(src, outW, outH, true) else src
            val tmp = File(filesDir, "${MainActivity.PREVIEW_SNAPSHOT_FILENAME}.tmp")
            val dst = File(filesDir, MainActivity.PREVIEW_SNAPSHOT_FILENAME)
            FileOutputStream(tmp).use { fos ->
                scaled.compress(Bitmap.CompressFormat.JPEG, 82, fos)
            }
            if (scaled !== src) scaled.recycle()
            tmp.renameTo(dst)
        } catch (_: Throwable) {
        }
    }

    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    private fun SessionRootUi() {
        // Pure OLED black canvas; displayCutoutPadding protects macOS menu bar from punch-holes
        // while keeping Android system status bar and navigation bar completely hidden.
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(VelaColors.OledBlack)
                .displayCutoutPadding()
        ) {
            // Native SurfaceView + BitmapOverlay + Touchpad + Sentinel IME Proxy
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx -> buildVideoAndInputContainer(ctx) }
            )

            // Transient Status Pill: ONLY shown while connecting, on error, or briefly (2.2s) on mode/orientation switches.
            // Disappears completely during active viewing so macOS menu bar stays 100% unobstructed.
            val bannerText = when {
                !isConnected -> statusText
                transientToast != null -> transientToast
                else -> null
            }
            AnimatedVisibility(
                visible = bannerText != null,
                enter = fadeIn(),
                exit = fadeOut(),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 10.dp)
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
                                    else if (lastError.isNotEmpty()) VelaColors.DestructiveRed
                                    else VelaColors.AccentBlue,
                                    CircleShape
                                )
                        )
                        Text(
                            text = bannerText.orEmpty(),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = VelaColors.TextPrimary
                        )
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
                        }) { Text("借用焦点", color = VelaColors.AccentBlue) }
                        TextButton(onClick = { focusNotice = null }) {
                            Text("取消", color = VelaColors.TextSecondary)
                        }
                    }
                }
            }

            // 120Hz Local IME Composing Preview Pill (floats right above keyboard)
            if (composingPreview.isNotEmpty()) {
                Surface(
                    color = VelaColors.GlassPillHigh,
                    shape = RoundedCornerShape(14.dp),
                    border = BorderStroke(1.dp, VelaColors.HairlineStrong),
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .imePadding()
                        .padding(bottom = 76.dp)
                ) {
                    Text(
                        text = composingPreview,
                        color = Color(0xFF93C5FD),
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
                        .padding(bottom = 80.dp, start = 14.dp, end = 14.dp)
                        .fillMaxWidth()
                ) {
                    Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        OutlinedTextField(
                            value = vText,
                            onValueChange = { voiceCapsuleText = it },
                            label = { Text("语音预览（终端防误回车）", fontSize = 12.sp) },
                            shape = RoundedCornerShape(14.dp),
                            colors = OutlinedTextFieldDefaults.colors(
                                focusedBorderColor = VelaColors.AccentBlue,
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
                                colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentBlue),
                                shape = RoundedCornerShape(18.dp)
                            ) { Text("仅填入", color = Color.White) }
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

            // Floating Liquid Glass Bottom Capsule + Expandable ⌘ Shortcut Strip + Detached `>` Collapse Circle
            Column(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 12.dp, start = 12.dp, end = 12.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                // Expandable ⌘ Shortcut Strip (clean monochrome keycaps, zero overflow clipping)
                AnimatedVisibility(
                    visible = dockExpanded && showShortcutStrip,
                    enter = fadeIn() + slideInVertically { it / 2 },
                    exit = fadeOut() + slideOutVertically { it / 2 }
                ) {
                    Surface(
                        color = VelaColors.GlassPillHigh,
                        shape = RoundedCornerShape(22.dp),
                        border = BorderStroke(1.dp, VelaColors.Hairline)
                    ) {
                        Row(
                            modifier = Modifier
                                .horizontalScroll(rememberScrollState())
                                .padding(horizontal = 10.dp, vertical = 6.dp),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            KeycapChip("Esc") { client.sendKeyTap(53) }
                            KeycapChip("Tab") { client.sendKeyTap(48) }
                            KeycapChip("⌃C") { client.sendKeyTap(8, 0x02) }
                            KeycapChip("⌘S") { client.sendKeyTap(1, 0x08) }
                            KeycapChip("⌘Z") { client.sendKeyTap(6, 0x08) }
                            KeycapChip("⌘C") { client.sendKeyTap(8, 0x08) }
                            KeycapChip("⌘V") { client.sendKeyTap(9, 0x08) }
                            KeycapChip("←") { client.sendKeyTap(123) }
                            KeycapChip("↑") { client.sendKeyTap(126) }
                            KeycapChip("↓") { client.sendKeyTap(125) }
                            KeycapChip("→") { client.sendKeyTap(124) }
                        }
                    }
                }

                // Main Liquid Glass Pill + Detached Right Collapse Circle `>`
                AnimatedVisibility(
                    visible = dockExpanded,
                    enter = fadeIn() + slideInVertically { it / 2 },
                    exit = fadeOut() + slideOutVertically { it / 2 }
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Surface(
                            color = VelaColors.GlassPill,
                            shape = RoundedCornerShape(26.dp),
                            border = BorderStroke(1.dp, VelaColors.Hairline)
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 5.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(2.dp)
                            ) {
                                CapsuleIconButton(
                                    icon = if (directTouchMode) VelaIcons.DirectTouch else VelaIcons.PointerArrow,
                                    contentDescription = if (directTouchMode) "直触模式" else "触控板模式",
                                    active = directTouchMode,
                                    onClick = {
                                        directTouchMode = !directTouchMode
                                        showToast(if (directTouchMode) "直触模式" else "触控板模式", 1400L)
                                    }
                                )
                                CapsuleIconButton(
                                    icon = VelaIcons.Keyboard,
                                    contentDescription = "输入法",
                                    onClick = { imeProxyView?.showKeyboard() }
                                )
                                CapsuleIconButton(
                                    icon = VelaIcons.Waveform,
                                    contentDescription = "语音输入",
                                    active = isListeningVoice,
                                    onClick = { toggleVoiceInput() }
                                )
                                CapsuleIconButton(
                                    icon = VelaIcons.WindowStack,
                                    contentDescription = "窗口管理",
                                    onClick = {
                                        client.requestWindows()
                                        showWindowsSheet = true
                                    }
                                )
                                CapsuleIconButton(
                                    icon = VelaIcons.CommandKey,
                                    contentDescription = "快捷键",
                                    active = showShortcutStrip,
                                    onClick = { showShortcutStrip = !showShortcutStrip }
                                )

                                Box(
                                    modifier = Modifier
                                        .padding(horizontal = 4.dp)
                                        .width(1.dp)
                                        .height(20.dp)
                                        .background(VelaColors.Divider)
                                )

                                CapsuleIconButton(
                                    icon = VelaIcons.MoreHorizontal,
                                    contentDescription = "更多与连接状态",
                                    onClick = { showMoreSheet = true }
                                )
                            }
                        }

                        // Detached circular `>` collapse handle (matching iOS Liquid Glass ergonomics)
                        Surface(
                            color = VelaColors.GlassPill,
                            shape = CircleShape,
                            border = BorderStroke(1.dp, VelaColors.Hairline),
                            modifier = Modifier
                                .size(48.dp)
                                .clip(CircleShape)
                                .semantics { contentDescription = "收起工具栏" }
                                .clickable {
                                    showShortcutStrip = false
                                    dockExpanded = false
                                }
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = VelaIcons.ChevronRight,
                                    contentDescription = "收起工具栏",
                                    tint = VelaColors.TextPrimary,
                                    modifier = Modifier.size(20.dp)
                                )
                            }
                        }
                    }
                }
            }

            // Collapsed Expand Handle: anchored safely inset from bottom-right edge (zero edge-back conflict)
            AnimatedVisibility(
                visible = !dockExpanded,
                enter = fadeIn() + slideInHorizontally { it / 2 },
                exit = fadeOut() + slideOutHorizontally { it / 2 },
                modifier = Modifier
                    .align(Alignment.BottomEnd)
                    .padding(end = 18.dp, bottom = 14.dp)
            ) {
                Surface(
                    color = VelaColors.GlassPill,
                    shape = CircleShape,
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier
                        .size(42.dp)
                        .clip(CircleShape)
                        .semantics { contentDescription = "展开工具栏" }
                        .clickable { dockExpanded = true }
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = VelaIcons.ChevronLeft,
                            contentDescription = "展开工具栏",
                            tint = VelaColors.TextPrimary,
                            modifier = Modifier.size(18.dp)
                        )
                    }
                }
            }

            // In-window Immersive OLED Bottom Sheets (never opens a separate Dialog window,
            // so Android system status bar and navigation bar stay 100% hidden!).
            ImmersiveOledSheet(
                visible = showMoreSheet,
                onDismiss = { showMoreSheet = false }
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 20.dp)
                        .padding(bottom = 24.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    // Live connection & stream telemetry card (clean 2-line hierarchy, zero awkward wraps)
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
                                    text = statsResolutionMode.ifEmpty { statusText },
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = VelaColors.TextPrimary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                                Text(
                                    text = buildString {
                                        if (connectedAddr.isNotEmpty()) append("$connectedAddr · ")
                                        append(if (isPortrait) "竖屏 HiDPI" else "横屏 HiDPI")
                                    },
                                    fontSize = 12.sp,
                                    color = VelaColors.TextSecondary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                        }
                    }

                    SheetActionRow(
                        icon = VelaIcons.Lock,
                        title = if (orientationLocked) "取消方向锁定" else "锁定当前屏幕方向",
                        subtitle = if (orientationLocked) "已锁定，旋转手机不切换副屏方向" else "自动 500ms 防抖原位切换横竖屏",
                        tint = if (orientationLocked) VelaColors.AccentBlue else VelaColors.TextPrimary,
                        onClick = {
                            orientationLocked = !orientationLocked
                            showMoreSheet = false
                            showToast(if (orientationLocked) "已锁定屏幕方向" else "已恢复自动横竖屏", 1500L)
                        }
                    )
                    SheetActionRow(
                        icon = VelaIcons.Refresh,
                        title = "刷新画面关键帧",
                        subtitle = "立即向 Mac 请求全新 HEVC IDR",
                        onClick = {
                            client.requestKeyframe()
                            showMoreSheet = false
                            showToast("已请求刷新关键帧", 1200L)
                        }
                    )
                    SheetActionRow(
                        icon = VelaIcons.CloseX,
                        title = "断开连接",
                        subtitle = "返回主机列表，Mac 副屏保活 10 分钟",
                        tint = VelaColors.DestructiveRed,
                        onClick = {
                            showMoreSheet = false
                            finish()
                        }
                    )
                }
            }

            // Window Pull / Return In-Window OLED Sheet
            ImmersiveOledSheet(
                visible = showWindowsSheet,
                onDismiss = { showWindowsSheet = false }
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 20.dp)
                        .padding(bottom = 24.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text("Mac 多屏窗口", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = VelaColors.TextPrimary)
                        TextButton(onClick = { client.requestWindows() }) {
                            Text("刷新", color = VelaColors.AccentBlue)
                        }
                    }
                    if (windowsList.isEmpty()) {
                        Text(
                            "正在读取窗口列表…",
                            fontSize = 14.sp,
                            color = VelaColors.TextSecondary,
                            modifier = Modifier.padding(vertical = 20.dp)
                        )
                    } else {
                        LazyColumn(
                            modifier = Modifier.heightIn(max = 360.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            items(windowsList) { w ->
                                Surface(
                                    color = if (w.onVirtual) Color(0xFF13263E) else VelaColors.CardSurface,
                                    shape = RoundedCornerShape(14.dp),
                                    border = BorderStroke(
                                        1.dp,
                                        if (w.onVirtual) VelaColors.AccentBlue.copy(alpha = 0.55f) else VelaColors.Hairline
                                    ),
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clip(RoundedCornerShape(14.dp))
                                        .clickable {
                                            if (w.onVirtual) client.returnWindow(w.windowId)
                                            else client.pullWindow(w.windowId)
                                            showWindowsSheet = false
                                        }
                                ) {
                                    Row(
                                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                                    ) {
                                        Column(Modifier.weight(1f)) {
                                            Text(
                                                text = w.title,
                                                fontSize = 15.sp,
                                                fontWeight = FontWeight.Medium,
                                                color = VelaColors.TextPrimary,
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis
                                            )
                                            Text(
                                                text = "${w.appName} · 屏 ${w.displayIndex}",
                                                fontSize = 12.sp,
                                                color = VelaColors.TextSecondary
                                            )
                                        }
                                        Surface(
                                            color = if (w.onVirtual) VelaColors.AccentBlue else VelaColors.ElevatedSurface,
                                            shape = RoundedCornerShape(10.dp)
                                        ) {
                                            Text(
                                                text = if (w.onVirtual) "归位" else "拉入",
                                                fontSize = 12.sp,
                                                fontWeight = FontWeight.Medium,
                                                color = Color.White,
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

            // Semantic Text Reader In-Window OLED Sheet (on-demand AX inspection)
            ImmersiveOledSheet(
                visible = axReaderContent != null,
                onDismiss = { axReaderContent = null }
            ) {
                axReaderContent?.let { (header, body) ->
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 20.dp)
                            .padding(bottom = 24.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Text(header, fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = VelaColors.TextPrimary)
                        Column(
                            modifier = Modifier
                                .heightIn(max = 340.dp)
                                .verticalScroll(rememberScrollState())
                        ) {
                            Text(
                                text = body.ifEmpty { "(无纯文本内容)" },
                                fontSize = 14.sp,
                                lineHeight = 20.sp,
                                color = VelaColors.TextSecondary
                            )
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun BoxScope.ImmersiveOledSheet(
        visible: Boolean,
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
        onClick: () -> Unit
    ) {
        Box(
            modifier = Modifier
                .size(40.dp)
                .clip(CircleShape)
                .background(if (active) VelaColors.AccentBlue.copy(alpha = 0.28f) else Color.Transparent)
                .semantics { this.contentDescription = contentDescription }
                .clickable(onClick = onClick),
            contentAlignment = Alignment.Center
        ) {
            Icon(
                imageVector = icon,
                contentDescription = contentDescription,
                tint = if (active) VelaColors.AccentBlue else VelaColors.TextPrimary,
                modifier = Modifier.size(20.dp)
            )
        }
    }

    @Composable
    private fun KeycapChip(label: String, onClick: () -> Unit) {
        Surface(
            color = VelaColors.ElevatedSurface,
            shape = RoundedCornerShape(10.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier
                .clip(RoundedCornerShape(10.dp))
                .clickable(onClick = onClick)
        ) {
            Text(
                text = label,
                color = VelaColors.TextPrimary,
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                modifier = Modifier.padding(horizontal = 11.dp, vertical = 7.dp)
            )
        }
    }

    @Composable
    private fun SheetActionRow(
        icon: ImageVector,
        title: String,
        subtitle: String,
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
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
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
                    Text(subtitle, fontSize = 12.sp, color = VelaColors.TextSecondary)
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
        val root = FrameLayout(ctx)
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
        this.videoSurfaceView = surfaceView
        this.videoStillOverlay = stillOverlay

        root.addOnLayoutChangeListener { _, left, top, right, bottom, oldLeft, oldTop, oldRight, oldBottom ->
            val newW = right - left
            val newH = bottom - top
            val oldW = oldRight - oldLeft
            val oldH = oldBottom - oldTop
            if (newW > 0 && newH > 0 && (newW != oldW || newH != oldH || currentViewportRect.width <= 0)) {
                relayoutVideoViews()
            }
        }

        val imeProxy = VelaImeProxyView(
            context = ctx,
            onComposingChanged = { c -> mainHandler.post { composingPreview = c } },
            onCommitText = { text -> client.sendTextCommit(text, bracketedPasteIfMultiline = true) },
            onBackspace = { count -> repeat(count) { client.sendKeyTap(51 /* Mac Delete/Backspace */) } },
            onEnter = { client.sendKeyTap(36 /* Mac Return */) }
        ).apply {
            layoutParams = FrameLayout.LayoutParams(1, 1)
        }
        this.imeProxyView = imeProxy

        val p = FrameSurfacePresenter(
            stillOverlayView = stillOverlay,
            onStatsUpdate = { fps, w, h, still ->
                val mode = if (still) "4:4:4 静止锐化" else "${fps}fps 硬解"
                statsResolutionMode = "${w}×${h} · $mode"
                statsBadge = "${w}×${h} · $mode · $connectedAddr"
            },
            onRequestKeyframe = { client.requestKeyframe() },
            onVideoSizeChanged = { w, h -> updateRemoteVideoSize(w, h) },
            onPreviewBitmapReady = { bmp -> savePreviewThumbnailAsync(bmp) }
        )
        this.presenter = p

        surfaceView.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) = p.attachSurface(holder.surface)
            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) =
                p.attachSurface(holder.surface)
            override fun surfaceDestroyed(holder: SurfaceHolder) = p.detachSurface()
        })

        val engine = TouchpadGestureEngine(
            isDirectMode = { directTouchMode },
            getViewportRect = {
                val rect = currentViewportRect
                if (rect.width > 0 && rect.height > 0) rect
                else VideoViewportRect(0, 0, root.width, root.height)
            },
            onMoveDelta = { dx, dy -> client.sendPointerDelta(dx, dy) },
            onMoveAbsolute = { x, y -> client.sendPointerMove(x, y) },
            onButton = { x, y, btn, down, cur -> client.sendPointerButton(x, y, btn, down, cur) },
            onScroll = { x, y, dx, dy, ph -> client.sendScroll(x, y, dx, dy, ph) },
            onLongPressInspect = { x, y -> client.inspectAx(x, y) }
        )
        this.gestureEngine = engine
        root.setOnTouchListener { _, ev -> engine.onTouchEvent(ev) }

        root.addView(surfaceView)
        root.addView(stillOverlay)
        root.addView(imeProxy)
        return root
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
            connectedAddr = remoteAddr
            isConnected = true
            statusText = "已连接 $remoteAddr"
            showToast("已连接 $remoteAddr", 1800L)
            // Persist TOFU fingerprint on first pair if none saved yet
            val prefs = getSharedPreferences("vela_hosts", Context.MODE_PRIVATE)
            if (prefs.getString("fingerprint", "").isNullOrBlank() && fingerprintHex.length == 64) {
                prefs.edit().putString("fingerprint", fingerprintHex).apply()
            }
            val (targetW, targetH) = currentTargetDisplaySize()
            val sent = client.sendHello(
                clientName = "${Build.MANUFACTURER} ${Build.MODEL}",
                width = targetW,
                height = targetH,
                scale = 2,
                portrait = isPortrait,
                hevc = true
            )
            android.util.Log.i("Vela", "sendHello ${targetW}x${targetH} portrait=$isPortrait ok=$sent")
        }
    }

    override fun onDisconnected(reason: String) {
        android.util.Log.w("Vela", "onDisconnected reason=$reason")
        mainHandler.post {
            isConnected = false
            statusText = "连接已断开: $reason"
        }
    }

    override fun onError(error: String) {
        android.util.Log.e("Vela", "onError error=$error")
        mainHandler.post {
            isConnected = false
            lastError = error
            statusText = "连接错误: $error"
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
                                    title = w.optString("title"),
                                    displayIndex = w.optInt("display_index", 1),
                                    onVirtual = w.optBoolean("is_on_virtual_display", false)
                                )
                            )
                        }
                        windowsList = items
                    }
                    root.has("AxInspectResponse") -> {
                        val o = root.getJSONObject("AxInspectResponse")
                        val role = o.optString("role")
                        val title = o.optString("title")
                        val text = o.optString("text")
                        axReaderContent = "$role · $title" to text
                    }
                }
            } catch (_: Throwable) {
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
        presenter?.submitStillFrame(gopId, frameId, width, height, payload)
    }

    override fun onDestroy() {
        super.onDestroy()
        orientationDebounce?.let { mainHandler.removeCallbacks(it) }
        toastHideRunnable?.let { mainHandler.removeCallbacks(it) }
        speechRecognizer?.destroy()
        gestureEngine?.release()
        presenter?.release()
        client.disconnect()
    }
}
