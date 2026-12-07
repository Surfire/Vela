package app.vela.android

import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val prefs = getSharedPreferences("vela_hosts", Context.MODE_PRIVATE)

        setContent {
            MaterialTheme(colorScheme = darkColorScheme()) {
                Surface(modifier = Modifier.fillMaxSize()) {
                    VelaHomeScreen(
                        initialName = prefs.getString("name", "My Mac") ?: "My Mac",
                        initialLanIp = prefs.getString("lan_ip", "") ?: "",
                        initialRemoteIp = prefs.getString("remote_ip", "") ?: "",
                        initialPort = prefs.getString("port", "47890") ?: "47890",
                        initialFingerprint = prefs.getString("fingerprint", "") ?: "",
                        onConnect = { name, lanIp, remoteIp, port, fp ->
                            prefs.edit()
                                .putString("name", name)
                                .putString("lan_ip", lanIp)
                                .putString("remote_ip", remoteIp)
                                .putString("port", port)
                                .putString("fingerprint", fp)
                                .apply()

                            val intent = Intent(this, SessionActivity::class.java).apply {
                                putExtra("name", name)
                                putExtra("lan_ip", lanIp.trim())
                                putExtra("remote_ip", remoteIp.trim())
                                putExtra("port", port.toIntOrNull() ?: 47890)
                                putExtra("fingerprint", fp.trim())
                            }
                            startActivity(intent)
                        }
                    )
                }
            }
        }
    }
}

@Composable
private fun VelaHomeScreen(
    initialName: String,
    initialLanIp: String,
    initialRemoteIp: String,
    initialPort: String,
    initialFingerprint: String,
    onConnect: (String, String, String, String, String) -> Unit
) {
    var name by remember { mutableStateOf(initialName) }
    var lanIp by remember { mutableStateOf(initialLanIp) }
    var remoteIp by remember { mutableStateOf(initialRemoteIp) }
    var port by remember { mutableStateOf(initialPort) }
    var fingerprint by remember { mutableStateOf(initialFingerprint) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .systemBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(20.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp)
    ) {
        Text("Vela", style = MaterialTheme.typography.headlineLarge)
        Text(
            "非侵入式远程 Mac · 不黑屏 · 横竖屏自适应 · 原生中文输入法直通",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant
        )

        Spacer(Modifier.height(4.dp))

        OutlinedTextField(
            value = name,
            onValueChange = { name = it },
            label = { Text("Mac 名称") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true
        )
        OutlinedTextField(
            value = lanIp,
            onValueChange = { lanIp = it },
            label = { Text("局域网 IP（Happy Eyeballs 优先竞速）") },
            placeholder = { Text("例如 192.168.1.100") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true
        )
        OutlinedTextField(
            value = remoteIp,
            onValueChange = { remoteIp = it },
            label = { Text("Tailscale / 远程 IP（兼容 FlClash TUN）") },
            placeholder = { Text("例如 100.64.x.x") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true
        )
        OutlinedTextField(
            value = port,
            onValueChange = { port = it },
            label = { Text("QUIC UDP 端口（默认 47890）") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true
        )
        OutlinedTextField(
            value = fingerprint,
            onValueChange = { fingerprint = it },
            label = { Text("TLS 指纹 SHA-256（首次留空自动记录 TOFU）") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true
        )

        Spacer(Modifier.height(8.dp))

        Button(
            onClick = { onConnect(name, lanIp, remoteIp, port, fingerprint) },
            modifier = Modifier
                .fillMaxWidth()
                .height(52.dp)
        ) {
            Text("连接 Mac（不黑屏虚拟副屏）")
        }

        Card(
            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text("连接说明", style = MaterialTheme.typography.titleSmall)
                Text(
                    "1. 在 Mac 终端运行 vela-host（默认 UDP 47890）。\n" +
                        "2. Vela 通过纯标准 Socket 并发探测局域网与 Tailscale IP，无需关闭 FlClash。\n" +
                        "3. 旋转手机自动在 500ms 后原位切换 Mac 副屏横竖屏 HiDPI 比例。",
                    style = MaterialTheme.typography.bodySmall
                )
            }
        }
    }
}
