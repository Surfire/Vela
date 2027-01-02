package app.vela.android.session

import app.vela.android.input.GAMEPAD_MAX_SLOTS
import app.vela.android.input.GamepadDeviceDescriptor
import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.GamepadHardwareProfile
import app.vela.android.input.GamepadRumbleCommand
import app.vela.android.input.GamepadTargetKind
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.prefs.CustomVirtualDisplayResolution
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.prefs.VirtualDisplayResolutionMode
import app.vela.android.service.KeepaliveHealthStatus
import app.vela.android.transport.UsbTransportMode
import app.vela.android.ui.VirtualGamepadConfig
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
    val lossPct: Float = 0f,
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
 * High-frequency telemetry state split out of [SessionUiState] so 4-6Hz FPS, 250ms live QUIC RTT,
 * bitrate, packet-loss, and remote-input timestamps never trigger full-overlay Compose
 * recomposition while the opt-in Telemetry HUD and More sheet are hidden.
 */
data class SessionTelemetryState(
    val liveFps: Int = 0,
    val hostFps: Int = 0,
    val liveStillActive: Boolean = false,
    val hasReceivedFpsSample: Boolean = false,
    val rttMs: Float = 0f,
    val p95RttMs: Float = 0f,
    val bitrateKbps: Int = 0,
    val lossPct: Float = 0f,
    val thermalThrottled: Boolean = false,
    val sampleCount: Int = 0,
    val lastPongAtMs: Long = 0L,
    val lastRemoteInputAtMs: Long = 0L
) {
    val effectiveFps: Int
        get() = if (liveFps > 0) liveFps else hostFps

    fun toSnapshot(): SessionTelemetrySnapshot = SessionTelemetrySnapshot(
        rttMs = rttMs,
        p95RttMs = p95RttMs,
        hostFps = hostFps,
        clientFps = liveFps,
        bitrateKbps = bitrateKbps,
        lossPct = lossPct,
        stillActive = liveStillActive,
        thermalThrottled = thermalThrottled,
        sampleCount = sampleCount
    )
}

/**
 * Parsed descriptor of one selectable display target advertised by a v0.6 host
 * (`ControlMessage::HostDisplaysUpdate`).
 */
data class HostDisplayOption(
    val id: String,
    val name: String,
    val width: Int = 0,
    val height: Int = 0,
    val scale: Int = 1,
    val isPrimary: Boolean = false,
    val isVirtual: Boolean = false
) {
    val displayLabel: String
        get() = when {
            isVirtual || id == "virtual" -> name.ifBlank { "虚拟副屏" }
            isPrimary || id == "primary" -> name.ifBlank { "主屏" }
            else -> name.ifBlank { id }
        }
}

/**
 * Parsed payload of `ControlMessage::HostDisplaysUpdate`.
 */
data class HostDisplaysUpdatePayload(
    val displays: List<HostDisplayOption>,
    val activeDisplayId: String,
    val virtualSupported: Boolean
)

/**
 * Physical pixel rectangle `[left, top, width, height]` carried inside `DisplayGeometryEntryV2`.
 */
data class DisplayRectPx(
    val left: Int = 0,
    val top: Int = 0,
    val width: Int = 0,
    val height: Int = 0
)

/**
 * Parsed entry of `ControlMessage::DisplayGeometryV2` (discriminant 62).
 */
data class DisplayGeometryEntryV2Payload(
    val epoch: Long = 0L,
    val stableDeviceId: String,
    val displayId: String,
    val desktopEpoch: Long = 0L,
    val monitorRectPx: DisplayRectPx = DisplayRectPx(),
    val workAreaPx: DisplayRectPx = DisplayRectPx(),
    val virtualDesktopRectPx: DisplayRectPx = DisplayRectPx(),
    val dpiX: Int = 96,
    val dpiY: Int = 96,
    val dpiPercent: Int = 100,
    val rotation: Int = 0,
    val captureRectPx: DisplayRectPx = DisplayRectPx(),
    val encodedWidth: Int = 0,
    val encodedHeight: Int = 0,
    val contentViewportPx: DisplayRectPx = DisplayRectPx(),
    val isPrimary: Boolean = false,
    val isVirtual: Boolean = false
) {
    val physicalWidth: Int
        get() = if (captureRectPx.width > 0) captureRectPx.width else monitorRectPx.width.coerceAtLeast(0)

    val physicalHeight: Int
        get() = if (captureRectPx.height > 0) captureRectPx.height else monitorRectPx.height.coerceAtLeast(0)

    val effectiveDpiPercent: Int
        get() = when {
            dpiPercent > 0 -> dpiPercent.coerceIn(100, 400)
            dpiX > 0 -> kotlin.math.round(dpiX * 100f / 96f).toInt().coerceIn(100, 400)
            else -> 100
        }
}

/**
 * Parsed payload of `ControlMessage::DisplayGeometryV2` (discriminant 62).
 */
data class DisplayGeometryV2Payload(
    val displays: List<DisplayGeometryEntryV2Payload>,
    val activeStableDeviceId: String?,
    val targetReselectRequired: Boolean = false
)

/**
 * Parsed payload of `ControlMessage::ProtocolExtensionCapabilities` (discriminant 63).
 */
data class ProtocolExtensionCapabilitiesPayload(
    val version: Int,
    val supportsDesktopStateV2: Boolean,
    val supportsDisplayGeometryV2: Boolean
)

/**
 * Six-state desktop classification matching Rust `DesktopStateKind` in `ControlMessage::DesktopStateV2` (61).
 */
enum class DesktopStateKind(val wireValue: String) {
    INTERACTIVE("interactive"),
    LOCKED("locked"),
    SECURE_PROMPT("secure_prompt"),
    ACCESS_DENIED("access_denied"),
    TRANSITIONING("transitioning"),
    PRE_LOGON("pre_logon");

    companion object {
        fun fromWire(raw: String?): DesktopStateKind {
            val normalized = raw?.trim()?.lowercase(java.util.Locale.US).orEmpty()
            return when (normalized) {
                "interactive" -> INTERACTIVE
                "locked" -> LOCKED
                "secure_prompt", "secureprompt" -> SECURE_PROMPT
                "access_denied", "accessdenied" -> ACCESS_DENIED
                "transitioning" -> TRANSITIONING
                "pre_logon", "prelogon" -> PRE_LOGON
                else -> INTERACTIVE
            }
        }
    }
}

/**
 * Parsed payload of `ControlMessage::DesktopStateV2` (discriminant 61).
 */
data class DesktopStateV2Payload(
    val sessionId: Long = 0L,
    val desktopEpoch: Long = 0L,
    val state: DesktopStateKind = DesktopStateKind.INTERACTIVE,
    val desktopName: String = "",
    val canCaptureSecureDesktop: Boolean = false,
    val canInjectSecureDesktop: Boolean = false,
    val canSendSas: Boolean = false,
    val inputFrozen: Boolean = false,
    val requiresUserAction: Boolean = false,
    val suggestedUsername: String = ""
)

/**
 * Parsed payload of `ControlMessage::UnlockSessionResponse` (discriminant 65).
 */
data class UnlockSessionResponsePayload(
    val requestId: Int,
    val accepted: Boolean,
    val errorCode: String? = null,
    val message: String = ""
)

/**
 * Parsed entry of `ControlMessage::DisplayThumbnailsResponse`.
 */
data class DisplayThumbnailPayload(
    val displayId: String,
    val width: Int,
    val height: Int,
    val jpegBase64: String
)

/**
 * Parsed payload of `ControlMessage::GamepadStatus` (discriminant 45).
 */
data class GamepadStatusPayload(
    val slot: Int,
    val connected: Boolean,
    val driverReady: Boolean,
    val kind: GamepadTargetKind,
    val message: String
)

/**
 * Parsed payload of `ControlMessage::GamepadRumble` (discriminant 46).
 */
data class GamepadRumblePayload(
    val slot: Int,
    val largeMotor: Int,
    val smallMotor: Int,
    val durationMs: Int
) {
    fun toCommand(): GamepadRumbleCommand = GamepadRumbleCommand(
        slot = slot,
        largeMotor = largeMotor,
        smallMotor = smallMotor,
        durationMs = durationMs
    ).sanitized()
}

/**
 * UI projection of one connected physical hardware gamepad and its assigned deterministic slot (`0..3`).
 */
data class ConnectedGamepadUiItem(
    val slot: Int,
    val descriptor: GamepadDeviceDescriptor
) {
    val deviceId: Int
        get() = descriptor.deviceId
    val name: String
        get() = descriptor.name
    val profile: GamepadHardwareProfile
        get() = descriptor.profile
    val hasVibrator: Boolean
        get() = descriptor.hasVibrator
}

/**
 * Connection lifecycle status of one host slot inside a multi-host session.
 */
enum class HostSlotStatus {
    ACTIVE,
    WARM_STANDBY,
    HANDSHAKING,
    CONNECTING,
    RECONNECTING,
    DISCONNECTED,
    SAVED
}

/**
 * Unified Android Activity + remote host virtual-display orientation mode.
 *
 * - [AUTO]: Obeys device/system rotation (`SCREEN_ORIENTATION_FULL_USER`) and syncs host virtual display.
 * - [LOCKED]: Locks both Android (`SCREEN_ORIENTATION_LOCKED`) and host orientation.
 * - [FORCE_PORTRAIT] / [FORCE_LANDSCAPE]: Explicitly overrides tablet system landscape lock or keyboard-dock
 *   orientation lock via `SCREEN_ORIENTATION_SENSOR_PORTRAIT` / `SCREEN_ORIENTATION_SENSOR_LANDSCAPE` while
 *   allowing the host virtual display to adapt immediately to the chosen orientation.
 */
enum class SessionOrientationMode {
    AUTO,
    LOCKED,
    FORCE_PORTRAIT,
    FORCE_LANDSCAPE;

    val blocksHostOrientationSync: Boolean
        get() = this == LOCKED
}

/**
 * Compact UI projection of a connected, warm-standby, or saved host for the More sheet
 * and Quick Switcher overlay.
 */
data class SessionHostSummary(
    val hostId: String,
    val hostName: String,
    val hostOs: String,
    val status: HostSlotStatus,
    val isActive: Boolean,
    val rttMs: Float = 0f,
    val activeDisplayId: String = "",
    val supportsV06Controls: Boolean = false,
    val displays: List<HostDisplayOption> = emptyList()
)

/**
 * Pure immutable UDF UI state for an active remote session.
 *
 * Isolation invariant: `VelaVideoSurfaceSlot` NEVER collects or reads this state, ensuring
 * 120Hz HUD, telemetry, toast, and sheet updates trigger ZERO recomposition on the native
 * `SurfaceView` video container.
 */
data class SessionUiState(
    val activeHostId: String = "",
    val hostName: String = "My Computer",
    val hostOs: String = "macos",
    val statusText: String = "正在连接…",
    val lastError: String = "",
    val connectedAddr: String = "",
    val isConnected: Boolean = false,
    val isHandshaking: Boolean = false,
    val hasFirstFrame: Boolean = false,
    val waitingForFrameRecovery: Boolean = false,
    val isReconnecting: Boolean = false,
    val isSessionHandoffReconnecting: Boolean = false,
    val reconnectExhausted: Boolean = false,
    val authRejected: Boolean = false,
    val liveFps: Int = 0,
    val liveStillActive: Boolean = false,
    val hasReceivedFpsSample: Boolean = false,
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
    val relativeMouseForced: Boolean = false,
    val orientationLocked: Boolean = false,
    val orientationMode: SessionOrientationMode = SessionOrientationMode.AUTO,
    val isPortrait: Boolean = true,
    val preferredRefreshHz: Int = VelaAppPrefs.DEFAULT_PREFERRED_REFRESH_HZ,
    val displayPlacement: String = VelaAppPrefs.DEFAULT_PHONE_DISPLAY_PLACEMENT,
    val virtualDisplayResolutionMode: VirtualDisplayResolutionMode = VelaAppPrefs.DEFAULT_VIRTUAL_DISPLAY_RESOLUTION_MODE,
    val customVirtualDisplayResolution: CustomVirtualDisplayResolution = CustomVirtualDisplayResolution(),
    val clientCursorEnabled: Boolean = VelaAppPrefs.DEFAULT_CLIENT_CURSOR_ENABLED,
    val videoColorMode: String = VelaAppPrefs.DEFAULT_VIDEO_COLOR_MODE,
    val swapCtrlAndCmd: Boolean = VelaAppPrefs.DEFAULT_SWAP_CTRL_CMD,
    val remoteAudioEnabled: Boolean = VelaAppPrefs.DEFAULT_REMOTE_AUDIO_ENABLED,
    val usbTransportMode: UsbTransportMode = VelaAppPrefs.DEFAULT_USB_TRANSPORT_MODE,
    val micStreamingEnabled: Boolean = false,
    val telemetryHudEnabled: Boolean = VelaAppPrefs.DEFAULT_TELEMETRY_HUD_ENABLED,
    val negotiatedColorPrimaries: String? = null,
    val negotiatedColorTransfer: String? = null,
    val showWindowsSheet: Boolean = false,
    val showMoreSheet: Boolean = false,
    val controlCenterSubPage: ControlCenterSubPage = ControlCenterSubPage.ROOT,
    val controlCenterReturnPage: ControlCenterSubPage? = null,
    val showShortcutEditorSheet: Boolean = false,
    val voiceCapsuleText: String? = null,
    val isListeningVoice: Boolean = false,
    val imeVisible: Boolean = false,
    val hostAudioSupported: Boolean = false,
    val hostP2pEndpointId: String = "",
    val hostFileTransferSupported: Boolean = false,
    val hostDisplays: List<HostDisplayOption> = emptyList(),
    val activeDisplayId: String = "",
    val hostSupportsDisplaySwitch: Boolean = false,
    val hostVirtualDisplaySupported: Boolean = true,
    val connectedHosts: List<SessionHostSummary> = emptyList(),
    val standbyHostCount: Int = 0,
    val activeAppBundleId: String = "",
    val activeAppName: String = "",
    val activeAppIsTerminal: Boolean = false,
    val lastPongAtMs: Long = 0L,
    val lastRemoteInputAtMs: Long = 0L,
    val telemetry: SessionTelemetrySnapshot = SessionTelemetrySnapshot(),
    val touchpadConfig: TouchpadTuningConfig = TouchpadTuningConfig(),
    val autoImeLocked: Boolean = false,
    val showGestureSettingsSheet: Boolean = false,
    val threeFingerRomConflictDetected: Boolean = false,
    val keepaliveHealth: KeepaliveHealthStatus = KeepaliveHealthStatus(
        notificationsGranted = true,
        ignoringBatteryOptimizations = true,
        fgsRunning = false
    ),
    val connectedHardwareGamepads: List<ConnectedGamepadUiItem> = emptyList(),
    val gamepadDriverReady: Boolean? = null,
    val gamepadStatusMessage: String? = null,
    val virtualGamepadVisible: Boolean = false,
    val virtualGamepadSlot: Int? = null,
    val virtualGamepadEditMode: Boolean = false,
    val showGamepadSettingsSheet: Boolean = false,
    val virtualGamepadConfig: VirtualGamepadConfig = VirtualGamepadConfig.DEFAULT,
    val gamepadEmulationMode: GamepadEmulationMode = VelaAppPrefs.DEFAULT_GAMEPAD_EMULATION_MODE,
    val gamepadStickDeadzone: Float = VelaAppPrefs.DEFAULT_GAMEPAD_STICK_DEADZONE,
    val gamepadSwapNintendoButtons: Boolean = VelaAppPrefs.DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS,
    val gamepadRumbleEnabled: Boolean = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_ENABLED,
    val gamepadRumbleIntensity: Float = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_INTENSITY,
    val gamepadPhoneRumbleFallback: Boolean = VelaAppPrefs.DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK
) {
    /**
     * Merges a live [SessionTelemetryState] leaf snapshot onto this structural [SessionUiState]
     * for leaf composables (Telemetry HUD / More sheet) and imperative callers (`store.current`).
     */
    fun withTelemetry(t: SessionTelemetryState): SessionUiState = copy(
        liveFps = t.liveFps,
        liveStillActive = t.liveStillActive,
        hasReceivedFpsSample = t.hasReceivedFpsSample,
        thermalThrottled = t.thermalThrottled,
        lastPongAtMs = t.lastPongAtMs,
        lastRemoteInputAtMs = t.lastRemoteInputAtMs,
        telemetry = t.toSnapshot()
    )
}

/**
 * Parsed payload of `ControlMessage::LiveSessionEvent` (discriminant 55).
 */
data class LiveSessionEventPayload(
    val eventJson: String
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

    fun parseHostDisplaysUpdate(obj: JSONObject): HostDisplaysUpdatePayload {
        val arr = obj.optJSONArray("displays")
        val displays = if (arr != null && arr.length() > 0) {
            buildList(arr.length()) {
                for (i in 0 until arr.length()) {
                    val item = arr.optJSONObject(i) ?: continue
                    val id = item.optString("id", "").trim()
                    if (id.isEmpty()) continue
                    val name = item.optString("name", "").trim()
                    val width = item.optInt("width", 0).coerceAtLeast(0)
                    val height = item.optInt("height", 0).coerceAtLeast(0)
                    val scale = item.optInt("scale", 1).coerceIn(1, 4)
                    val isPrimary = item.optBoolean("is_primary", id == "primary")
                    val isVirtual = item.optBoolean("is_virtual", id == "virtual")
                    add(
                        HostDisplayOption(
                            id = id,
                            name = name,
                            width = width,
                            height = height,
                            scale = scale,
                            isPrimary = isPrimary,
                            isVirtual = isVirtual
                        )
                    )
                }
            }
        } else {
            emptyList()
        }
        val activeId = obj.optString("active_display_id", "").trim()
        val virtualSupported = obj.optBoolean("virtual_supported", displays.any { it.isVirtual })
        return HostDisplaysUpdatePayload(
            displays = displays,
            activeDisplayId = activeId,
            virtualSupported = virtualSupported
        )
    }

    fun parseDisplayThumbnails(obj: JSONObject): List<DisplayThumbnailPayload> {
        val arr = obj.optJSONArray("thumbnails") ?: return emptyList()
        if (arr.length() == 0) return emptyList()
        return buildList(arr.length()) {
            for (i in 0 until arr.length()) {
                val item = arr.optJSONObject(i) ?: continue
                val displayId = item.optString("display_id", "").trim()
                val jpegBase64 = item.optString("jpeg_base64", "").trim()
                if (displayId.isEmpty() || jpegBase64.isEmpty()) continue
                val width = item.optInt("width", 0).coerceAtLeast(0)
                val height = item.optInt("height", 0).coerceAtLeast(0)
                add(
                    DisplayThumbnailPayload(
                        displayId = displayId,
                        width = width,
                        height = height,
                        jpegBase64 = jpegBase64
                    )
                )
            }
        }
    }

    fun parseGamepadStatus(obj: JSONObject): GamepadStatusPayload {
        val slot = obj.optInt("slot", 0).coerceIn(0, GAMEPAD_MAX_SLOTS - 1)
        val connected = obj.optBoolean("connected", false)
        val driverReady = obj.optBoolean("driver_ready", false)
        val rawKind = if (obj.has("kind") && !obj.isNull("kind")) obj.optString("kind", "") else null
        val kind = GamepadTargetKind.fromWire(rawKind)
        val message = if (obj.has("message") && !obj.isNull("message")) {
            obj.optString("message", "").trim()
        } else {
            ""
        }
        return GamepadStatusPayload(
            slot = slot,
            connected = connected,
            driverReady = driverReady,
            kind = kind,
            message = message
        )
    }

    fun parseGamepadRumble(obj: JSONObject): GamepadRumblePayload {
        val slot = obj.optInt("slot", 0).coerceIn(0, GAMEPAD_MAX_SLOTS - 1)
        val largeMotor = obj.optInt("large_motor", 0).coerceIn(0, 255)
        val smallMotor = obj.optInt("small_motor", 0).coerceIn(0, 255)
        val durationMs = obj.optInt("duration_ms", 0).coerceIn(0, 65535)
        return GamepadRumblePayload(
            slot = slot,
            largeMotor = largeMotor,
            smallMotor = smallMotor,
            durationMs = durationMs
        )
    }

    fun parseLiveSessionEvent(obj: JSONObject): LiveSessionEventPayload? {
        val eventJson = obj.optString("event_json", "").trim()
        if (eventJson.isEmpty()) return null
        return LiveSessionEventPayload(eventJson = eventJson)
    }

    private fun parseRectPx(arr: org.json.JSONArray?): DisplayRectPx {
        if (arr == null || arr.length() < 4) return DisplayRectPx()
        return DisplayRectPx(
            left = arr.optInt(0, 0),
            top = arr.optInt(1, 0),
            width = arr.optInt(2, 0).coerceAtLeast(0),
            height = arr.optInt(3, 0).coerceAtLeast(0)
        )
    }

    fun parseDisplayGeometryV2(obj: JSONObject): DisplayGeometryV2Payload {
        val arr = obj.optJSONArray("displays")
        val displays = if (arr != null && arr.length() > 0) {
            buildList(arr.length()) {
                for (i in 0 until arr.length()) {
                    val item = arr.optJSONObject(i) ?: continue
                    val displayId = item.optString("display_id", "").trim()
                    val stableDeviceId = item.optString("stable_device_id", "").trim()
                    if (displayId.isEmpty() && stableDeviceId.isEmpty()) continue
                    add(
                        DisplayGeometryEntryV2Payload(
                            epoch = item.optLong("epoch", 0L).coerceAtLeast(0L),
                            stableDeviceId = stableDeviceId,
                            displayId = displayId,
                            desktopEpoch = item.optLong("desktop_epoch", 0L).coerceAtLeast(0L),
                            monitorRectPx = parseRectPx(item.optJSONArray("monitor_rect_px")),
                            workAreaPx = parseRectPx(item.optJSONArray("work_area_px")),
                            virtualDesktopRectPx = parseRectPx(item.optJSONArray("virtual_desktop_rect_px")),
                            dpiX = item.optInt("dpi_x", 96).coerceAtLeast(0),
                            dpiY = item.optInt("dpi_y", 96).coerceAtLeast(0),
                            dpiPercent = item.optInt("dpi_percent", 100).coerceAtLeast(0),
                            rotation = item.optInt("rotation", 0).coerceIn(0, 270),
                            captureRectPx = parseRectPx(item.optJSONArray("capture_rect_px")),
                            encodedWidth = item.optInt("encoded_width", 0).coerceAtLeast(0),
                            encodedHeight = item.optInt("encoded_height", 0).coerceAtLeast(0),
                            contentViewportPx = parseRectPx(item.optJSONArray("content_viewport_px")),
                            isPrimary = item.optBoolean("is_primary", displayId == "primary"),
                            isVirtual = item.optBoolean("is_virtual", displayId == "virtual")
                        )
                    )
                }
            }
        } else {
            emptyList()
        }
        val activeStable = if (obj.has("active_stable_device_id") && !obj.isNull("active_stable_device_id")) {
            obj.optString("active_stable_device_id", "").trim().takeIf { it.isNotEmpty() }
        } else {
            null
        }
        val reselect = obj.optBoolean("target_reselect_required", false)
        return DisplayGeometryV2Payload(
            displays = displays,
            activeStableDeviceId = activeStable,
            targetReselectRequired = reselect
        )
    }

    fun parseProtocolExtensionCapabilities(obj: JSONObject): ProtocolExtensionCapabilitiesPayload {
        return ProtocolExtensionCapabilitiesPayload(
            version = obj.optInt("version", 1).coerceIn(0, 65535),
            supportsDesktopStateV2 = obj.optBoolean("supports_desktop_state_v2", false),
            supportsDisplayGeometryV2 = obj.optBoolean("supports_display_geometry_v2", false)
        )
    }

    fun parseDesktopStateV2(obj: JSONObject): DesktopStateV2Payload {
        val state = DesktopStateKind.fromWire(obj.optString("state", "interactive"))
        val canCapture = obj.optBoolean("can_capture_secure_desktop", false)
        val inputFrozen = obj.optBoolean("input_frozen", false)
        val canInject = if (obj.has("can_inject_secure_desktop") && !obj.isNull("can_inject_secure_desktop")) {
            obj.optBoolean("can_inject_secure_desktop", false)
        } else {
            canCapture && !inputFrozen
        }
        val requiresUserAction = if (obj.has("requires_user_action") && !obj.isNull("requires_user_action")) {
            obj.optBoolean("requires_user_action", false)
        } else {
            state == DesktopStateKind.ACCESS_DENIED
        }
        return DesktopStateV2Payload(
            sessionId = obj.optLong("session_id", 0L).coerceAtLeast(0L),
            desktopEpoch = obj.optLong("desktop_epoch", 0L).coerceAtLeast(0L),
            state = state,
            desktopName = obj.optString("desktop_name", "").trim(),
            canCaptureSecureDesktop = canCapture,
            canInjectSecureDesktop = canInject,
            canSendSas = obj.optBoolean("can_send_sas", false),
            inputFrozen = inputFrozen,
            requiresUserAction = requiresUserAction,
            suggestedUsername = obj.optString("suggested_username", "").trim()
        )
    }

    fun parseUnlockSessionResponse(obj: JSONObject): UnlockSessionResponsePayload {
        val errorCode = if (obj.has("error_code") && !obj.isNull("error_code")) {
            obj.optString("error_code", "").trim().takeIf { it.isNotEmpty() }
        } else {
            null
        }
        return UnlockSessionResponsePayload(
            requestId = obj.optInt("request_id", 0).coerceAtLeast(0),
            accepted = obj.optBoolean("accepted", false),
            errorCode = errorCode,
            message = if (obj.has("message") && !obj.isNull("message")) {
                obj.optString("message", "").trim()
            } else {
                ""
            }
        )
    }
}

/**
 * Classifies disconnect reasons emitted by Rust `vela-transport` / JNI so non-retriable mTLS
 * authorization rejections stop auto-reconnect immediately with actionable user guidance, and
 * clean Windows/macOS session handoffs preserve the last rendered frame with fast reconnect.
 */
object SessionDisconnectClassifier {
    enum class DisconnectReasonKind {
        AUTH_REJECTED,
        SESSION_HANDOFF,
        STANDARD
    }

    private val authCode = Regex("""(?:^|[\s(])401(?:$|[\s),:;])""")
    private val handoffMessages = setOf("session handoff", "session_handoff", "server shutdown")
    private val explicitClose = listOf(
        "cancel", "locally closed", "closed locally", "client shutdown", "peer closed connection ("
    )

    fun isAuthRejected(reason: String): Boolean {
        val lower = reason.lowercase(java.util.Locale.US)
        return authCode.containsMatchIn(lower) ||
            lower.contains("invalid peer certificate") ||
            lower.contains("fingerprint mismatch") ||
            lower.contains("unauthorized") ||
            lower.contains("client_upgrade_required") ||
            lower.contains("auth_timeout") ||
            lower.contains("auth_read_failed") ||
            lower.contains("peer_id_mismatch")
    }

    fun isSessionHandoff(reason: String): Boolean {
        val detail = reason.trim().lowercase(java.util.Locale.US)
            .removePrefix("control closed: ")
            .removePrefix("connection closed: ")
            .removePrefix("applicationclose: ")
            .removeSurrounding("quic read error: connection lost (", ")")
            .removePrefix("closed by peer: ")
            .removeSuffix(" (code 0)")
        return detail in handoffMessages
    }

    // Never promote an explicit close or a failed handoff to an unlock-time network drop.
    fun isUnexpectedDisconnect(reason: String): Boolean {
        val lower = reason.trim().lowercase(java.util.Locale.US)
        return lower.isNotEmpty() && lower != "closed" && lower != "peer disconnected" &&
            (!lower.contains("(code ") || lower.contains("(code 0)")) &&
            explicitClose.none(lower::contains) && handoffMessages.none(lower::contains)
    }

    fun classify(reason: String): DisconnectReasonKind = when {
        isAuthRejected(reason) -> DisconnectReasonKind.AUTH_REJECTED
        isSessionHandoff(reason) -> DisconnectReasonKind.SESSION_HANDOFF
        else -> DisconnectReasonKind.STANDARD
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
