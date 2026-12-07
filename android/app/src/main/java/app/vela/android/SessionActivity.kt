package app.vela.android

import android.content.Context
import android.content.Intent
import android.content.res.Configuration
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
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import app.vela.android.input.TouchpadGestureEngine
import app.vela.android.input.VelaImeProxyView
import app.vela.android.transport.VelaNativeCallback
import app.vela.android.transport.VelaNativeClient
import app.vela.android.video.FrameSurfacePresenter
import app.vela.android.video.VideoViewportRect
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import org.json.JSONObject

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
    private var currentViewportRect: VideoViewportRect = VideoViewportRect(0, 0, 0, 0)

    private var statusText by mutableStateOf("正在通过 QUIC 并发连接…")
    private var lastError by mutableStateOf("")
    private var connectedAddr by mutableStateOf("")
    private var statsBadge by mutableStateOf("")
    private var composingPreview by mutableStateOf("")
    private var dockExpanded by mutableStateOf(true)
    private var directTouchMode by mutableStateOf(false)
    private var orientationLocked by mutableStateOf(false)
    private var isPortrait by mutableStateOf(true)

    // Focus-Borrow confirmation notice (shown when Mac physical HID is active <1.5s)
    private var focusNotice by mutableStateOf<Triple<String, Float, Float>?>(null)

    // Window pull/return sheet & AX semantic reader sheet
    private var showWindowsSheet by mutableStateOf(false)
    private var windowsList by mutableStateOf<List<MacWindowItem>>(emptyList())
    private var axReaderContent by mutableStateOf<Pair<String, String>?>(null)

    // Voice preview capsule (physical-level terminal safety: never auto-Enter!)
    private var voiceCapsuleText by mutableStateOf<String?>(null)
    private var isListeningVoice by mutableStateOf(false)

    private var orientationDebounce: Runnable? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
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

            MaterialTheme(colorScheme = darkColorScheme()) {
                SessionRootUi()
            }
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val nowPortrait = newConfig.orientation == Configuration.ORIENTATION_PORTRAIT
        if (nowPortrait == isPortrait) return
        isPortrait = nowPortrait
        if (orientationLocked) return

        // 500ms debounce so accidental phone tilts don't flap Mac VirtualDisplay orientation.
        orientationDebounce?.let { mainHandler.removeCallbacks(it) }
        val task = Runnable {
            val (targetW, targetH) = currentTargetDisplaySize()
            client.sendOrientation(nowPortrait, targetW, targetH, 2)
        }
        orientationDebounce = task
        mainHandler.postDelayed(task, 500L)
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

    @Composable
    private fun SessionRootUi() {
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(Color.Black)
                .systemBarsPadding()
        ) {
            // Native SurfaceView + BitmapOverlay + Touchpad + Sentinel IME Proxy
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx -> buildVideoAndInputContainer(ctx) }
            )

            // Top compact status / stats pill
            Row(
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 8.dp)
                    .background(Color(0x99000000), RoundedCornerShape(20.dp))
                    .padding(horizontal = 12.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Text(
                    text = if (statsBadge.isNotEmpty()) statsBadge else statusText,
                    style = MaterialTheme.typography.labelSmall,
                    color = Color.White
                )
            }

            // Focus-Borrow Notice (when Mac user is actively typing/mousing <1.5s)
            focusNotice?.let { (reason, nx, ny) ->
                Surface(
                    color = Color(0xDD1E293B),
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .padding(top = 44.dp, start = 16.dp, end = 16.dp)
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Text(reason, style = MaterialTheme.typography.bodySmall, color = Color.White, modifier = Modifier.weight(1f))
                        TextButton(onClick = {
                            client.sendConfirmFocusBorrow(nx, ny, "Left")
                            focusNotice = null
                        }) { Text("借用焦点") }
                        TextButton(onClick = { focusNotice = null }) { Text("取消") }
                    }
                }
            }

            // 120Hz Local IME Composing Preview Pill (zero round-trip lag while typing Pinyin!)
            if (composingPreview.isNotEmpty()) {
                Surface(
                    color = Color(0xEE111827),
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .padding(bottom = 78.dp)
                ) {
                    Text(
                        text = "输入中: $composingPreview",
                        color = Color(0xFF93C5FD),
                        style = MaterialTheme.typography.bodyMedium,
                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 6.dp)
                    )
                }
            }

            // Voice Preview Capsule (terminal-safe: explicit [仅填入] vs [填入并回车 ↵])
            voiceCapsuleText?.let { vText ->
                Surface(
                    color = Color(0xF00F172A),
                    shape = RoundedCornerShape(16.dp),
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .padding(bottom = 84.dp, start = 12.dp, end = 12.dp)
                        .fillMaxWidth()
                ) {
                    Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedTextField(
                            value = vText,
                            onValueChange = { voiceCapsuleText = it },
                            label = { Text("语音预览（终端防误回车）") },
                            modifier = Modifier.fillMaxWidth()
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button(onClick = {
                                client.sendTextCommit(vText, bracketedPasteIfMultiline = true)
                                voiceCapsuleText = null
                            }) { Text("仅填入") }
                            OutlinedButton(onClick = {
                                client.sendTextCommit(vText, bracketedPasteIfMultiline = true)
                                client.sendKeyTap(36 /* Return */)
                                voiceCapsuleText = null
                            }) { Text("填入并回车 ↵") }
                            TextButton(onClick = { voiceCapsuleText = null }) { Text("取消") }
                        }
                    }
                }
            }

            // Unified Collapsible Bottom Dock (single clean surface, zero floating-orb clutter)
            Column(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp, vertical = 8.dp),
                horizontalAlignment = Alignment.CenterHorizontally
            ) {
                if (!dockExpanded) {
                    Box(
                        modifier = Modifier
                            .width(88.dp)
                            .height(22.dp)
                            .background(Color(0x99334155), RoundedCornerShape(11.dp))
                            .clickable { dockExpanded = true },
                        contentAlignment = Alignment.Center
                    ) {
                        Text("▲ Vela", style = MaterialTheme.typography.labelSmall, color = Color.White)
                    }
                } else {
                    Surface(
                        color = Color(0xD90F172A),
                        shape = RoundedCornerShape(18.dp),
                        modifier = Modifier.fillMaxWidth()
                    ) {
                        Row(
                            modifier = Modifier
                                .horizontalScroll(rememberScrollState())
                                .padding(horizontal = 8.dp, vertical = 6.dp),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            DockChip(if (isListeningVoice) "🎤 识别中…" else "🎤 语音") { toggleVoiceInput() }
                            DockChip("⌨️ 输入法") { imeProxyView?.showKeyboard() }
                            DockChip("🪟 窗口") {
                                client.requestWindows()
                                showWindowsSheet = true
                            }
                            DockChip(if (directTouchMode) "👆 直触" else "🖱 触控板") {
                                directTouchMode = !directTouchMode
                            }
                            DockChip(if (orientationLocked) "🔒 方向锁" else if (isPortrait) "📱 竖屏" else "📱 横屏") {
                                orientationLocked = !orientationLocked
                            }
                            // Context-ready quick keys (Esc, Tab, Ctrl+C, ⌘S, ⌘Z)
                            DockChip("Esc") { client.sendKeyTap(53) }
                            DockChip("Tab") { client.sendKeyTap(48) }
                            DockChip("⌃C") { client.sendKeyTap(8, 0x02) }
                            DockChip("⌘S") { client.sendKeyTap(1, 0x08) }
                            DockChip("⌘Z") { client.sendKeyTap(6, 0x08) }
                            DockChip("▼") { dockExpanded = false }
                        }
                    }
                }
            }

            // Window Pull / Return Dialog
            if (showWindowsSheet) {
                AlertDialog(
                    onDismissRequest = { showWindowsSheet = false },
                    title = { Text("Mac 多屏窗口（一键拉入手机副屏）") },
                    text = {
                        LazyColumn(
                            modifier = Modifier.heightIn(max = 360.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            items(windowsList) { w ->
                                Surface(
                                    color = if (w.onVirtual) Color(0xFF1E3A5F) else Color(0xFF1E293B),
                                    shape = RoundedCornerShape(10.dp),
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clickable {
                                            if (w.onVirtual) client.returnWindow(w.windowId)
                                            else client.pullWindow(w.windowId)
                                            showWindowsSheet = false
                                        }
                                ) {
                                    Column(Modifier.padding(10.dp)) {
                                        Text("${w.appName} · 屏${w.displayIndex}", style = MaterialTheme.typography.labelSmall, color = Color(0xFF93C5FD))
                                        Text(w.title, style = MaterialTheme.typography.bodyMedium, maxLines = 1)
                                        Text(
                                            if (w.onVirtual) "已在手机副屏 · 点击归位" else "点击拉到手机副屏",
                                            style = MaterialTheme.typography.labelSmall,
                                            color = Color(0xFF94A3B8)
                                        )
                                    }
                                }
                            }
                        }
                    },
                    confirmButton = {
                        TextButton(onClick = { client.requestWindows() }) { Text("刷新") }
                    },
                    dismissButton = {
                        TextButton(onClick = { showWindowsSheet = false }) { Text("关闭") }
                    }
                )
            }

            // Semantic Text Reader Dialog (on-demand AX inspection)
            axReaderContent?.let { (header, body) ->
                AlertDialog(
                    onDismissRequest = { axReaderContent = null },
                    title = { Text(header) },
                    text = {
                        Column(Modifier.heightIn(max = 340.dp)) {
                            Text(body.ifEmpty { "(无纯文本内容)" }, style = MaterialTheme.typography.bodySmall)
                        }
                    },
                    confirmButton = {
                        TextButton(onClick = { axReaderContent = null }) { Text("关闭") }
                    }
                )
            }
        }
    }

    @Composable
    private fun DockChip(label: String, onClick: () -> Unit) {
        Surface(
            color = Color(0xFF1E293B),
            shape = RoundedCornerShape(12.dp),
            modifier = Modifier.clickable(onClick = onClick)
        ) {
            Text(
                text = label,
                color = Color.White,
                style = MaterialTheme.typography.labelMedium,
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp)
            )
        }
    }

    private fun buildVideoAndInputContainer(ctx: Context): FrameLayout {
        val root = FrameLayout(ctx)

        val surfaceView = SurfaceView(ctx).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER
            )
        }
        val stillOverlay = ImageView(ctx).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT,
                Gravity.CENTER
            )
            scaleType = ImageView.ScaleType.FIT_CENTER
            visibility = View.GONE
        }
        this.videoRootContainer = root
        this.videoSurfaceView = surfaceView
        this.videoStillOverlay = stillOverlay

        root.addOnLayoutChangeListener { _, left, top, right, bottom, oldLeft, oldTop, oldRight, oldBottom ->
            val newW = right - left
            val newH = bottom - top
            val oldW = oldRight - oldLeft
            val oldH = oldBottom - oldTop
            if (newW > 0 && newH > 0 && (newW != oldW || newH != oldH || !currentViewportRect.isValid)) {
                currentViewportRect = VideoViewportRect.computeFitRect(newW, newH, remoteVideoWidth, remoteVideoHeight)
                root.post { relayoutVideoViews() }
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
                statsBadge = "${w}×${h} · $mode · $connectedAddr"
            },
            onRequestKeyframe = { client.requestKeyframe() },
            onVideoSizeChanged = { w, h -> updateRemoteVideoSize(w, h) }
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
                if (currentViewportRect.isValid) {
                    currentViewportRect
                } else {
                    VideoViewportRect.computeFitRect(root.width, root.height, remoteVideoWidth, remoteVideoHeight)
                }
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
            statusText = "已连接 $remoteAddr"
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
        mainHandler.post { statusText = "连接已断开: $reason" }
    }

    override fun onError(error: String) {
        android.util.Log.e("Vela", "onError error=$error")
        mainHandler.post {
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
        speechRecognizer?.destroy()
        gestureEngine?.release()
        presenter?.release()
        client.disconnect()
    }
}
