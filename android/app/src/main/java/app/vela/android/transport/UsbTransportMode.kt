package app.vela.android.transport

import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException

/**
 * User-selectable USB ADB wired transport priority mode.
 *
 * `jniCode` is a cross-boundary ABI contract shared with Rust `vela-ffi` (`android_jni.rs`)
 * and `vela-transport` (`UsbTransportPriority`):
 * - `0` = `PreferUsb` (AUTO)
 * - `1` = `UsbOnly` (USB_ONLY)
 * - `2` = `PreferLan` (WIRELESS_FIRST)
 */
enum class UsbTransportMode(
    val prefKey: String,
    val jniCode: Int,
    val shortLabel: String,
    val title: String,
    val subtitle: String
) {
    AUTO(
        prefKey = "auto",
        jniCode = 0,
        shortLabel = "优先 USB",
        title = "智能（插线优先 USB）",
        subtitle = "插线并开启 USB 调试时自动走有线，拔线无缝切回 Wi-Fi / P2P"
    ),
    USB_ONLY(
        prefKey = "usb_only",
        jniCode = 1,
        shortLabel = "仅 USB",
        title = "仅 USB 有线（ADB）",
        subtitle = "强制只走数据线 ADB 通道，完全不走 Wi-Fi / 流量 / P2P"
    ),
    WIRELESS_FIRST(
        prefKey = "wireless_first",
        jniCode = 2,
        shortLabel = "优先无线",
        title = "优先无线（Wi-Fi / P2P）",
        subtitle = "优先 Wi-Fi / 局域网直连，无线不可用时再用 USB 兜底"
    );

    companion object {
        fun fromPrefKey(raw: String?): UsbTransportMode =
            entries.firstOrNull { it.prefKey.equals(raw?.trim(), ignoreCase = true) } ?: AUTO
    }
}

/**
 * Pure JVM-testable policy for USB ADB mid-session auto-switch, manual mode-change reconnects,
 * and `USB_ONLY` input isolation.
 */
object UsbAutoSwitchPolicy {
    const val USB_ADB_BRIDGE_PORT: Int = 47891
    val USB_PROBE_DELAYS_MS: LongArray = longArrayOf(1500L, 4000L)
    const val USB_ONLY_CONNECT_FAILED_MESSAGE: String =
        "USB 有线连接失败：请确认数据线已插稳、手机已开启「USB 调试」并授权电脑、电脑端已安装 adb 且正在运行 Vela Host"
    const val USB_ONLY_BRIDGE_INTERRUPTED_MESSAGE: String =
        "USB 有线通道已中断或电脑端未响应：请重新插拔数据线（优先使用电脑主板原生 USB 口）并确认电脑端 Vela Host 正常运行"

    /**
     * Probes whether the local `adb reverse` TCP listener actually forwards to a live PC bridge.
     *
     * On Android, `adbd` accepts TCP on `127.0.0.1:47891` *before* forwarding over USB; if the
     * PC-side bridge is dead or stalled, `adbd` accepts and immediately sends TCP FIN/EOF within
     * 1-5ms. Reading with a short `soTimeout` distinguishes a stale tunnel (`read() == -1` or
     * reset -> `false`) from a live QUIC-over-TCP bridge waiting for Client Initial
     * (`SocketTimeoutException` -> `true`).
     */
    fun probeBridgeSocketAlive(
        host: String = "127.0.0.1",
        port: Int = USB_ADB_BRIDGE_PORT,
        connectTimeoutMs: Int = 150,
        eofCheckMs: Int = 35
    ): Boolean = try {
        Socket().use { socket ->
            socket.connect(InetSocketAddress(host, port), connectTimeoutMs.coerceAtLeast(1))
            socket.soTimeout = eofCheckMs.coerceAtLeast(1)
            try {
                socket.getInputStream().read() >= 0
            } catch (_: SocketTimeoutException) {
                true
            }
        }
    } catch (_: Throwable) {
        false
    }

    /**
     * Maps raw transport/Rust errors in `USB_ONLY` mode to actionable Chinese diagnostics.
     */
    fun formatUsbOnlyFailureMessage(rawError: String?): String {
        val normalized = rawError?.trim()?.lowercase().orEmpty()
        if (normalized.isEmpty()) {
            return USB_ONLY_CONNECT_FAILED_MESSAGE
        }
        val bridgeInterrupted =
            normalized.contains("eof") ||
                normalized.contains("closed by peer") ||
                normalized.contains("broken pipe") ||
                normalized.contains("reset") ||
                normalized.contains("handshake timed out") ||
                normalized.contains("timed out")
        return if (bridgeInterrupted) {
            USB_ONLY_BRIDGE_INTERRUPTED_MESSAGE
        } else {
            USB_ONLY_CONNECT_FAILED_MESSAGE
        }
    }

    /**
     * Debounces rapid manual retry taps while allowing immediate retry after `minIntervalMs`
     * or monotonic clock rollback.
     */
    fun shouldThrottleManualRetry(
        nowMs: Long,
        lastManualRetryMs: Long,
        minIntervalMs: Long = 600L
    ): Boolean = lastManualRetryMs > 0L && (nowMs - lastManualRetryMs) in 0L until minIntervalMs

    fun shouldAutoSwitchToUsb(
        mode: UsbTransportMode,
        isConnected: Boolean,
        currentPathKind: ConnectionPathKind,
        remoteScreenLocked: Boolean,
        attachEpoch: Long,
        lastAutoSwitchedEpoch: Long
    ): Boolean =
        (mode == UsbTransportMode.AUTO || mode == UsbTransportMode.USB_ONLY) &&
            isConnected &&
            currentPathKind != ConnectionPathKind.USB_WIRED &&
            !remoteScreenLocked &&
            attachEpoch > lastAutoSwitchedEpoch

    fun shouldReconnectAfterModeChange(
        newMode: UsbTransportMode,
        isConnected: Boolean,
        currentPathKind: ConnectionPathKind
    ): Boolean {
        if (!isConnected) return false
        return when (newMode) {
            UsbTransportMode.USB_ONLY -> currentPathKind != ConnectionPathKind.USB_WIRED
            UsbTransportMode.AUTO -> currentPathKind != ConnectionPathKind.USB_WIRED
            UsbTransportMode.WIRELESS_FIRST -> currentPathKind == ConnectionPathKind.USB_WIRED
        }
    }

    fun resolveConnectInputs(
        mode: UsbTransportMode,
        endpoints: List<String>,
        p2pEnabled: Boolean
    ): Pair<List<String>, Boolean> =
        if (mode == UsbTransportMode.USB_ONLY) {
            emptyList<String>() to false
        } else {
            endpoints to p2pEnabled
        }
}
