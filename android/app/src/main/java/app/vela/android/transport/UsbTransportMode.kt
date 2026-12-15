package app.vela.android.transport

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
