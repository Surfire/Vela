package app.vela.android

import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.BitmapFactory
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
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
import app.vela.android.transport.VelaPairingPayload
import app.vela.android.ui.VelaColors
import app.vela.android.ui.VelaIcons
import app.vela.android.ui.VelaQrScannerOverlay
import app.vela.android.ui.VelaTheme
import app.vela.android.ui.applyVelaEdgeToEdge
import java.io.File

class MainActivity : ComponentActivity() {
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
                    previewBitmap = previewBitmap,
                    onSaveConfig = { name, lanIp, remoteIp, port, fp ->
                        saveHostPrefs(prefs, name, lanIp, remoteIp, port, fp)
                    },
                    onConnect = { name, lanIp, remoteIp, port, fp ->
                        saveHostPrefs(prefs, name, lanIp, remoteIp, port, fp)
                        val intent = Intent(this, SessionActivity::class.java).apply {
                            putExtra("name", name.trim().ifEmpty { "My Mac" })
                            putExtra("lan_ip", lanIp.trim())
                            putExtra("remote_ip", remoteIp.trim())
                            putExtra("port", port.trim().toIntOrNull() ?: 47890)
                            putExtra("fingerprint", fp.trim())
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
        fp: String
    ) {
        prefs.edit()
            .putString("name", name.trim())
            .putString("lan_ip", lanIp.trim())
            .putString("remote_ip", remoteIp.trim())
            .putString("port", port.trim().ifEmpty { "47890" })
            .putString("fingerprint", fp.trim())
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
    previewBitmap: ImageBitmap?,
    onSaveConfig: (String, String, String, String, String) -> Unit,
    onConnect: (String, String, String, String, String) -> Unit
) {
    val context = LocalContext.current
    var name by remember { mutableStateOf(initialName) }
    var lanIp by remember { mutableStateOf(initialLanIp) }
    var remoteIp by remember { mutableStateOf(initialRemoteIp) }
    var port by remember { mutableStateOf(initialPort) }
    var fingerprint by remember { mutableStateOf(initialFingerprint) }

    val hasAnyEndpoint = lanIp.isNotBlank() || remoteIp.isNotBlank()
    var showConfigSheet by remember { mutableStateOf(false) }
    var showInfoSheet by remember { mutableStateOf(false) }
    var showQrScanner by remember { mutableStateOf(false) }
    var sheetFeedback by remember { mutableStateOf<Pair<String, Boolean>?>(null) }

    fun applyPairingPayload(payload: VelaPairingPayload, autoConnect: Boolean) {
        val resolvedName = payload.name.ifBlank { name.ifBlank { "My Mac" } }
        val resolvedPort = payload.port.toString()
        name = resolvedName
        lanIp = payload.lanIp
        remoteIp = payload.tailscaleIp
        port = resolvedPort
        fingerprint = payload.fingerprint
        onSaveConfig(resolvedName, payload.lanIp, payload.tailscaleIp, resolvedPort, payload.fingerprint)
        if (autoConnect) {
            showQrScanner = false
            showConfigSheet = false
            onConnect(resolvedName, payload.lanIp, payload.tailscaleIp, resolvedPort, payload.fingerprint)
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
            sheetFeedback = "已解析配对码并自动填入所有字段" to false
            true
        } else {
            sheetFeedback = "剪贴板中未找到有效的 Vela 配对码" to true
            false
        }
    }

    val networkLabel = remember(lanIp, remoteIp) {
        when {
            lanIp.isNotBlank() && remoteIp.isNotBlank() -> "LAN · Tailscale"
            lanIp.isNotBlank() -> "局域网 · $lanIp"
            remoteIp.isNotBlank() -> "Tailscale · $remoteIp"
            else -> "未配置连接地址"
        }
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(VelaColors.OledBlack)
            .statusBarsPadding()
            .navigationBarsPadding()
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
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
                    contentDescription = "关于与设置",
                    onClick = { showInfoSheet = true }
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

            Spacer(Modifier.height(18.dp))

            // Large bold header matching sleek minimalist OLED hierarchy
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Text(
                    text = "电脑",
                    fontSize = 34.sp,
                    fontWeight = FontWeight.Bold,
                    color = VelaColors.TextPrimary,
                    letterSpacing = (-0.5).sp
                )
                Surface(
                    color = VelaColors.ElevatedSurface,
                    shape = RoundedCornerShape(10.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline)
                ) {
                    Text(
                        text = "Vela",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextSecondary,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                    )
                }
            }

            Spacer(Modifier.height(22.dp))

            // Hero Rounded Host Preview Card
            Surface(
                color = VelaColors.CardSurface,
                shape = RoundedCornerShape(28.dp),
                border = BorderStroke(1.dp, VelaColors.Hairline),
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .heightIn(min = 260.dp, max = 380.dp)
                    .clickable {
                        if (hasAnyEndpoint) onConnect(name, lanIp, remoteIp, port, fingerprint)
                        else showConfigSheet = true
                    }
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

            Spacer(Modifier.height(24.dp))

            // Centered Host Title & Subtitle
            Column(
                modifier = Modifier.fillMaxWidth(),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Text(
                    text = name.ifBlank { "My Mac" },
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

            Spacer(Modifier.height(26.dp))

            // Primary Connect Pill CTA + Circular `...` Config Trigger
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
                        .clickable {
                            if (hasAnyEndpoint) {
                                onConnect(name, lanIp, remoteIp, port, fingerprint)
                            } else {
                                showConfigSheet = true
                            }
                        }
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
                        .clickable { showConfigSheet = true }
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

            Spacer(Modifier.weight(1f, fill = true))

            // Quiet single-line status footer
            Text(
                text = if (fingerprint.length == 64) {
                    "mTLS 1.3 指纹已固定 · UDP :${port.ifBlank { "47890" }}"
                } else {
                    "QUIC 并发直通 LAN / Tailscale / FlClash · 首次连接自动 TOFU"
                },
                fontSize = 12.sp,
                color = VelaColors.TextTertiary,
                modifier = Modifier
                    .align(Alignment.CenterHorizontally)
                    .padding(bottom = 8.dp)
            )
        }
    }

    // Progressive-Disclosure Host Config Bottom Sheet
    if (showConfigSheet) {
        ModalBottomSheet(
            onDismissRequest = { showConfigSheet = false },
            containerColor = VelaColors.SheetSurface,
            contentColor = VelaColors.TextPrimary,
            dragHandle = { BottomSheetDefaults.DragHandle(color = VelaColors.HairlineStrong) }
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 20.dp)
                    .padding(bottom = 28.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                Text(
                    text = "主机连接配置",
                    fontSize = 20.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Text(
                    text = "同时填写局域网与 Tailscale IP 时，Vela 通过 Happy Eyeballs 并发竞速直通，无需关闭 FlClash。",
                    fontSize = 13.sp,
                    color = VelaColors.TextSecondary
                )

                // Quick 1-tap QR Scan & Paste Pairing Code actions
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

                VelaSheetField(
                    value = name,
                    onValueChange = { name = it },
                    label = "Mac 名称",
                    placeholder = "例如 M4 MacBook Pro"
                )
                VelaSheetField(
                    value = lanIp,
                    onValueChange = { lanIp = it },
                    label = "局域网 IP（优先竞速）",
                    placeholder = "例如 192.168.1.100"
                )
                VelaSheetField(
                    value = remoteIp,
                    onValueChange = { remoteIp = it },
                    label = "Tailscale / 远程 IP（兼容 FlClash TUN）",
                    placeholder = "例如 100.64.x.x"
                )
                VelaSheetField(
                    value = port,
                    onValueChange = { port = it },
                    label = "QUIC UDP 端口",
                    placeholder = "47890"
                )
                VelaSheetField(
                    value = fingerprint,
                    onValueChange = { fingerprint = it },
                    label = "TLS 指纹 SHA-256（首次留空自动记录）",
                    placeholder = "64 位十六进制指纹"
                )

                if (fingerprint.isNotBlank()) {
                    TextButton(
                        onClick = { fingerprint = "" },
                        contentPadding = PaddingValues(horizontal = 4.dp, vertical = 0.dp)
                    ) {
                        Text("清除已固定指纹（重新 TOFU 配对）", color = VelaColors.DestructiveRed, fontSize = 13.sp)
                    }
                }

                Spacer(Modifier.height(4.dp))

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    OutlinedButton(
                        onClick = {
                            onSaveConfig(name, lanIp, remoteIp, port, fingerprint)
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
                            if (lanIp.isNotBlank() || remoteIp.isNotBlank()) {
                                onConnect(name, lanIp, remoteIp, port, fingerprint)
                            } else {
                                onSaveConfig(name, lanIp, remoteIp, port, fingerprint)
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

    // Minimal About / Setup Info Sheet
    if (showInfoSheet) {
        ModalBottomSheet(
            onDismissRequest = { showInfoSheet = false },
            containerColor = VelaColors.SheetSurface,
            contentColor = VelaColors.TextPrimary,
            dragHandle = { BottomSheetDefaults.DragHandle(color = VelaColors.HairlineStrong) }
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp)
                    .padding(bottom = 28.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                Text("Vela · 非侵入式远程 Mac", fontSize = 20.sp, fontWeight = FontWeight.SemiBold)
                Text(
                    "• 虚拟 HiDPI 副屏全程不黑屏、不锁屏，物理键鼠与远程操控内核级隔离。\n" +
                        "• 旋转手机自动 500ms 防抖并在同一虚拟屏原位切换横竖屏比例。\n" +
                        "• 哨兵缓冲原生 IME 直通水杉 / 微信 / Jovi / Gboard，Mac 三级 Unicode 零剪贴板污染。\n" +
                        "• 运动态 MediaCodec 零拷贝硬解 + 静止 250ms 无损锐化叠图。",
                    fontSize = 14.sp,
                    lineHeight = 22.sp,
                    color = VelaColors.TextSecondary
                )
                Text(
                    "Mac 端启动命令：./vela-host --port ${port.ifBlank { "47890" }}",
                    fontSize = 12.sp,
                    color = VelaColors.TextTertiary
                )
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
private fun CircularIconButton(
    icon: ImageVector,
    contentDescription: String,
    onClick: () -> Unit
) {
    Surface(
        color = VelaColors.CircleButton,
        shape = CircleShape,
        border = BorderStroke(1.dp, VelaColors.Hairline),
        modifier = Modifier
            .size(44.dp)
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
        // Minimal macOS traffic lights + menu bar hint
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
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Icon(
                imageVector = VelaIcons.MacMonitor,
                contentDescription = null,
                tint = VelaColors.TextTertiary,
                modifier = Modifier.size(34.dp)
            )
            Text(
                text = "HiDPI 虚拟副屏",
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = VelaColors.TextSecondary,
                textAlign = TextAlign.Center,
                maxLines = 1
            )
            Text(
                text = "连接后自动展示实时预览",
                fontSize = 11.sp,
                color = VelaColors.TextTertiary,
                textAlign = TextAlign.Center,
                maxLines = 2
            )
        }
        // Subtle bottom dock bar hint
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
