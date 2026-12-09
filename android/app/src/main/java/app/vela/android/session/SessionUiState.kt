package app.vela.android.session

import app.vela.android.prefs.VelaAppPrefs
import org.json.JSONObject

/**
 * Pending incoming host-to-Android file transfer offer awaiting user confirmation.
 */
data class PendingIncomingFileOffer(
    val transferId: Long,
    val filename: String,
    val sizeBytes: Long,
    val sha256Hex: String = ""
)

/**
 * Focus-borrow confirmation prompt shown when macOS physical HID was recently active (<1.5s).
 */
data class FocusBorrowNotice(
    val reason: String,
    val xNorm: Float,
    val yNorm: Float
)

/**
 * Parsed payload of `ControlMessage::AxInspectResponse`.
 */
data class AxInspectSnapshot(
    val role: String,
    val title: String,
    val text: String,
    val actions: List<String>
) {
    val hasContent: Boolean
        get() = role.isNotBlank() || title.isNotBlank() || text.isNotBlank() || actions.isNotEmpty()
}

/**
 * Parsed payload of `ControlMessage::DisplayChanged` including optional v0.5 HDR/P3 color space.
 */
data class DisplayChangedPayload(
    val width: Int,
    val height: Int,
    val scale: Int,
    val orientation: String,
    val colorPrimaries: String?,
    val colorTransfer: String?
)

/**
 * Parsed payload of `ControlMessage::Pong`.
 */
data class PongTelemetrySample(
    val tsUs: Long,
    val hostRttUs: Long,
    val hostFps: Int,
    val bitrateKbps: Int
)

/**
 * Opt-in Glass-to-Glass latency and transport telemetry snapshot rendered only when
 * `SessionUiState.telemetryHudEnabled` is turned on.
 */
data class SessionTelemetrySnapshot(
    val rttMs: Float = 0f,
    val p95RttMs: Float = 0f,
    val hostFps: Int = 0,
    val clientFps: Int = 0,
    val bitrateKbps: Int = 0,
    val stillActive: Boolean = false,
    val thermalThrottled: Boolean = false,
    val sampleCount: Int = 0
) {
    val effectiveFps: Int
        get() = if (clientFps > 0) clientFps else hostFps

    val formattedBitrate: String
        get() = when {
            bitrateKbps >= 1_000 -> String.format(java.util.Locale.US, "%.1f Mbps", bitrateKbps / 1000f)
            bitrateKbps > 0 -> "$bitrateKbps kbps"
            else -> "--"
        }
}

/**
 * Pure immutable UDF UI state for an active remote session.
 *
 * Isolation invariant: `VelaVideoSurfaceSlot` NEVER collects or reads this state, ensuring
 * 120Hz HUD, telemetry, toast, and sheet updates trigger ZERO recomposition on the native
 * `SurfaceView` video container.
 */
data class SessionUiState(
    val hostName: String = "My Computer",
    val hostOs: String = "macos",
    val statusText: String = "正在连接…",
    val lastError: String = "",
    val connectedAddr: String = "",
    val isConnected: Boolean = false,
    val hasFirstFrame: Boolean = false,
    val isReconnecting: Boolean = false,
    val reconnectExhausted: Boolean = false,
    val authRejected: Boolean = false,
    val liveFps: Int = 0,
    val liveStillActive: Boolean = false,
    val thermalThrottled: Boolean = false,
    val transientToast: String? = null,
    val ambientBadgeText: String? = null,
    val fileTransferBanner: String? = null,
    val focusNotice: FocusBorrowNotice? = null,
    val pendingIncomingFileOffer: PendingIncomingFileOffer? = null,
    val axInspectSnapshot: AxInspectSnapshot? = null,
    val dockExpanded: Boolean = true,
    val showShortcutStrip: Boolean = false,
    val directTouchMode: Boolean = false,
    val orientationLocked: Boolean = false,
    val isPortrait: Boolean = true,
    val preferredRefreshHz: Int = VelaAppPrefs.DEFAULT_PREFERRED_REFRESH_HZ,
    val displayPlacement: String = VelaAppPrefs.DEFAULT_PHONE_DISPLAY_PLACEMENT,
    val clientCursorEnabled: Boolean = VelaAppPrefs.DEFAULT_CLIENT_CURSOR_ENABLED,
    val videoColorMode: String = VelaAppPrefs.DEFAULT_VIDEO_COLOR_MODE,
    val swapCtrlAndCmd: Boolean = VelaAppPrefs.DEFAULT_SWAP_CTRL_CMD,
    val sessionAutoAcceptFiles: Boolean = VelaAppPrefs.DEFAULT_AUTO_ACCEPT_FILES,
    val remoteAudioEnabled: Boolean = VelaAppPrefs.DEFAULT_REMOTE_AUDIO_ENABLED,
    val micStreamingEnabled: Boolean = false,
    val telemetryHudEnabled: Boolean = VelaAppPrefs.DEFAULT_TELEMETRY_HUD_ENABLED,
    val negotiatedColorPrimaries: String? = null,
    val negotiatedColorTransfer: String? = null,
    val showWindowsSheet: Boolean = false,
    val showMoreSheet: Boolean = false,
    val showShortcutEditorSheet: Boolean = false,
    val voiceCapsuleText: String? = null,
    val isListeningVoice: Boolean = false,
    val imeVisible: Boolean = false,
    val hostAudioSupported: Boolean = false,
    val hostP2pEndpointId: String = "",
    val hostFileTransferSupported: Boolean = false,
    val activeAppBundleId: String = "",
    val activeAppName: String = "",
    val activeAppIsTerminal: Boolean = false,
    val telemetry: SessionTelemetrySnapshot = SessionTelemetrySnapshot()
)

/**
 * Pure JVM-testable JSON parsers for control-channel telemetry & AX inspection messages.
 */
object SessionControlParser {
    fun parseDisplayChanged(obj: JSONObject): DisplayChangedPayload {
        val width = obj.optInt("width", 0).coerceAtLeast(0)
        val height = obj.optInt("height", 0).coerceAtLeast(0)
        val scale = obj.optInt("scale", 2).coerceIn(1, 4)
        val orientation = obj.optString("orientation", "").trim()
        val primaries = if (obj.has("color_primaries") && !obj.isNull("color_primaries")) {
            obj.optString("color_primaries", "").trim().takeIf { it.isNotEmpty() }
        } else {
            null
        }
        val transfer = if (obj.has("color_transfer") && !obj.isNull("color_transfer")) {
            obj.optString("color_transfer", "").trim().takeIf { it.isNotEmpty() }
        } else {
            null
        }
        return DisplayChangedPayload(
            width = width,
            height = height,
            scale = scale,
            orientation = orientation,
            colorPrimaries = primaries,
            colorTransfer = transfer
        )
    }

    fun parsePong(obj: JSONObject): PongTelemetrySample {
        val tsUs = obj.optLong("ts_us", 0L).coerceAtLeast(0L)
        val rttUs = obj.optLong("rtt_us", 0L).coerceAtLeast(0L)
        val fps = obj.optInt("fps", 0).coerceIn(0, 240)
        val bitrateKbps = obj.optInt("bitrate_kbps", 0).coerceAtLeast(0)
        return PongTelemetrySample(
            tsUs = tsUs,
            hostRttUs = rttUs,
            hostFps = fps,
            bitrateKbps = bitrateKbps
        )
    }

    fun parseAxInspectResponse(obj: JSONObject): AxInspectSnapshot {
        val role = obj.optString("role", "").trim()
        val title = obj.optString("title", "").trim()
        val text = obj.optString("text", "").trim()
        val actionsArr = obj.optJSONArray("actions")
        val actions = if (actionsArr != null && actionsArr.length() > 0) {
            buildList(actionsArr.length()) {
                for (i in 0 until actionsArr.length()) {
                    val item = actionsArr.optString(i, "").trim()
                    if (item.isNotEmpty()) add(item)
                }
            }
        } else {
            emptyList()
        }
        return AxInspectSnapshot(
            role = role,
            title = title,
            text = text,
            actions = actions
        )
    }
}

/**
 * Classifies disconnect reasons emitted by Rust `vela-transport` / JNI so non-retriable mTLS
 * authorization rejections stop auto-reconnect immediately with actionable user guidance.
 */
object SessionDisconnectClassifier {
    fun isAuthRejected(reason: String): Boolean {
        val lower = reason.lowercase(java.util.Locale.US)
        return lower.contains("401") ||
            lower.contains("unauthorized") ||
            lower.contains("client_upgrade_required") ||
            lower.contains("auth_timeout") ||
            lower.contains("auth_read_failed") ||
            lower.contains("peer_id_mismatch")
    }

    fun formatAuthRejectedMessage(reason: String, hadPairingToken: Boolean): String {
        val lower = reason.lowercase(java.util.Locale.US)
        return when {
            lower.contains("client_upgrade_required") ->
                "客户端版本过低，请升级到 Vela v0.5+ 后重新扫码配对"
            hadPairingToken ->
                "配对令牌已失效或被主机拒绝，请返回重新扫描主机最新二维码"
            else ->
                "主机已启用 v0.5 安全配对，请返回重新扫描主机二维码"
        }
    }
}
