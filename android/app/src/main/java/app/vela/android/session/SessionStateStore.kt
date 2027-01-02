package app.vela.android.session

import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.prefs.CustomVirtualDisplayResolution
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.prefs.VirtualDisplayResolutionMode
import app.vela.android.service.KeepaliveHealthStatus
import app.vela.android.transport.UsbTransportMode
import app.vela.android.ui.VirtualGamepadConfig
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlin.math.ceil

/**
 * Fixed-capacity zero-allocation ring buffer for computing nearest-rank p95 RTT percentiles
 * in pure JVM tests and opt-in telemetry HUD updates.
 */
internal class RttWindowBuffer(capacity: Int = 32) {
    private val samples = FloatArray(capacity.coerceAtLeast(4))
    private val scratch = FloatArray(samples.size)
    private var count: Int = 0
    private var cursor: Int = 0

    @Synchronized
    fun record(rttMs: Float): Float {
        if (!rttMs.isFinite() || rttMs < 0f) return currentP95Ms()
        samples[cursor] = rttMs
        cursor = (cursor + 1) % samples.size
        if (count < samples.size) {
            count += 1
        }
        return currentP95Ms()
    }

    @Synchronized
    fun currentP95Ms(): Float {
        if (count == 0) return 0f
        for (i in 0 until count) {
            scratch[i] = samples[i]
        }
        scratch.sort(0, count)
        val idx = (ceil(count * 0.95).toInt() - 1).coerceIn(0, count - 1)
        return scratch[idx]
    }

    @Synchronized
    fun reset() {
        count = 0
        cursor = 0
    }
}

/**
 * Pure JVM-testable unidirectional state store for [SessionActivity].
 *
 * Splits low-frequency structural/UI state ([state]) from high-frequency telemetry ([telemetryState]:
 * FPS, 250ms live QUIC RTT, bitrate, packet-loss, Pong/input timestamps) so 4-6Hz telemetry ticks
 * emit ONLY on [telemetryState] (collected inside the opt-in Telemetry HUD leaf composable) and
 * cause ZERO full-overlay recomposition when the HUD is hidden.
 *
 * [current] returns the merged snapshot (`state.value.withTelemetry(telemetryState.value)`) so
 * imperative readers and existing control-vector tests always observe consistent live telemetry.
 */
class SessionStateStore(initialState: SessionUiState = SessionUiState()) {
    private val _state = MutableStateFlow(initialState)
    val state: StateFlow<SessionUiState> = _state.asStateFlow()

    private val _telemetryState = MutableStateFlow(
        SessionTelemetryState(
            liveFps = initialState.liveFps,
            hostFps = initialState.telemetry.hostFps,
            liveStillActive = initialState.liveStillActive,
            hasReceivedFpsSample = initialState.hasReceivedFpsSample,
            rttMs = initialState.telemetry.rttMs,
            p95RttMs = initialState.telemetry.p95RttMs,
            bitrateKbps = initialState.telemetry.bitrateKbps,
            lossPct = initialState.telemetry.lossPct,
            thermalThrottled = initialState.thermalThrottled || initialState.telemetry.thermalThrottled,
            sampleCount = initialState.telemetry.sampleCount,
            lastPongAtMs = initialState.lastPongAtMs,
            lastRemoteInputAtMs = initialState.lastRemoteInputAtMs
        )
    )
    val telemetryState: StateFlow<SessionTelemetryState> = _telemetryState.asStateFlow()

    val currentTelemetry: SessionTelemetryState
        get() = _telemetryState.value

    val current: SessionUiState
        get() = _state.value.withTelemetry(_telemetryState.value)

    private val rttWindow = RttWindowBuffer(capacity = 32)

    fun initialize(
        hostId: String = "",
        hostName: String,
        hostOs: String,
        directTouchMode: Boolean,
        remoteAudioEnabled: Boolean,
        preferredRefreshHz: Int,
        displayPlacement: String,
        clientCursorEnabled: Boolean,
        videoColorMode: String,
        swapCtrlAndCmd: Boolean,
        telemetryHudEnabled: Boolean,
        isPortrait: Boolean,
        touchpadConfig: TouchpadTuningConfig = TouchpadTuningConfig(),
        autoImeLocked: Boolean = false,
        keepaliveHealth: KeepaliveHealthStatus = KeepaliveHealthStatus(
            notificationsGranted = true,
            ignoringBatteryOptimizations = true,
            fgsRunning = false
        ),
        virtualGamepadConfig: VirtualGamepadConfig = VirtualGamepadConfig.DEFAULT,
        gamepadEmulationMode: GamepadEmulationMode = VelaAppPrefs.DEFAULT_GAMEPAD_EMULATION_MODE,
        gamepadStickDeadzone: Float = VelaAppPrefs.DEFAULT_GAMEPAD_STICK_DEADZONE,
        gamepadSwapNintendoButtons: Boolean = VelaAppPrefs.DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS,
        gamepadRumbleEnabled: Boolean = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_ENABLED,
        gamepadRumbleIntensity: Float = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_INTENSITY,
        gamepadPhoneRumbleFallback: Boolean = VelaAppPrefs.DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK,
        usbTransportMode: UsbTransportMode = VelaAppPrefs.DEFAULT_USB_TRANSPORT_MODE,
        virtualDisplayResolutionMode: VirtualDisplayResolutionMode = VelaAppPrefs.DEFAULT_VIRTUAL_DISPLAY_RESOLUTION_MODE,
        customVirtualDisplayResolution: CustomVirtualDisplayResolution = CustomVirtualDisplayResolution(),
        dockExpanded: Boolean = true
    ) {
        rttWindow.reset()
        _state.update {
            it.copy(
                activeHostId = hostId,
                hostName = hostName.ifBlank { "My Computer" },
                hostOs = hostOs.ifBlank { it.hostOs },
                directTouchMode = directTouchMode,
                remoteAudioEnabled = remoteAudioEnabled,
                preferredRefreshHz = preferredRefreshHz,
                displayPlacement = displayPlacement,
                virtualDisplayResolutionMode = virtualDisplayResolutionMode,
                customVirtualDisplayResolution = customVirtualDisplayResolution.normalized(),
                clientCursorEnabled = clientCursorEnabled,
                videoColorMode = videoColorMode,
                swapCtrlAndCmd = swapCtrlAndCmd,
                telemetryHudEnabled = telemetryHudEnabled,
                isPortrait = isPortrait,
                touchpadConfig = touchpadConfig.sanitized(),
                autoImeLocked = autoImeLocked,
                keepaliveHealth = keepaliveHealth,
                virtualGamepadConfig = virtualGamepadConfig.sanitized(),
                gamepadEmulationMode = gamepadEmulationMode,
                gamepadStickDeadzone = VelaAppPrefs.sanitizeGamepadStickDeadzone(gamepadStickDeadzone),
                gamepadSwapNintendoButtons = gamepadSwapNintendoButtons,
                gamepadRumbleEnabled = gamepadRumbleEnabled,
                gamepadRumbleIntensity = VelaAppPrefs.sanitizeGamepadRumbleIntensity(gamepadRumbleIntensity),
                gamepadPhoneRumbleFallback = gamepadPhoneRumbleFallback,
                usbTransportMode = usbTransportMode,
                dockExpanded = dockExpanded
            )
        }
    }

    fun onInitialConnectAttempt() {
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                hasFirstFrame = false,
                waitingForFrameRecovery = false,
                isSessionHandoffReconnecting = false,
                lastError = "",
                reconnectExhausted = false,
                authRejected = false
            )
        }
    }

    fun onInitialConnectFailed(port: Int, overrideStatusText: String? = null) {
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                hasFirstFrame = false,
                waitingForFrameRecovery = false,
                isReconnecting = false,
                isSessionHandoffReconnecting = false,
                reconnectExhausted = true,
                statusText = when {
                    !overrideStatusText.isNullOrBlank() -> overrideStatusText
                    it.lastError.isEmpty() -> "连接失败：请确认电脑已运行 Vela Host (UDP $port)"
                    else -> it.statusText
                }
            )
        }
    }

    /**
     * Records that QUIC/mTLS transport connected and `Hello` is in flight, before `HelloAck`
     * confirms authentication and session readiness. Keeps `isConnected = false` and
     * `isHandshaking = true` so pre-HelloAck connections never show "已连接" or unlock input.
     */
    fun onTransportConnected(
        remoteAddr: String,
        statusText: String = "正在握手认证…",
        preserveFrameForHandoff: Boolean = false
    ) {
        _state.update {
            val keepHandoff = preserveFrameForHandoff || it.isSessionHandoffReconnecting
            it.copy(
                isConnected = false,
                isHandshaking = true,
                hasFirstFrame = if (keepHandoff) it.hasFirstFrame else false,
                waitingForFrameRecovery = false,
                isReconnecting = false,
                isSessionHandoffReconnecting = keepHandoff,
                reconnectExhausted = false,
                authRejected = false,
                lastError = "",
                connectedAddr = remoteAddr,
                statusText = if (keepHandoff) {
                    if (WindowsLockUnlockPolicy.isWindowsHost(it.hostOs)) {
                        "正在切换 Windows 桌面会话…"
                    } else {
                        "正在切换桌面会话…"
                    }
                } else {
                    statusText
                }
            )
        }
    }

    fun onConnected(remoteAddr: String, connectedLabel: String) {
        rttWindow.reset()
        _telemetryState.update {
            it.copy(
                liveFps = 0,
                liveStillActive = false,
                hasReceivedFpsSample = false,
                rttMs = 0f,
                p95RttMs = 0f,
                lossPct = 0f,
                sampleCount = 0,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L
            )
        }
        _state.update {
            it.copy(
                isConnected = true,
                isHandshaking = false,
                waitingForFrameRecovery = false,
                isReconnecting = false,
                reconnectExhausted = false,
                authRejected = false,
                lastError = "",
                connectedAddr = remoteAddr,
                statusText = connectedLabel,
                liveFps = 0,
                liveStillActive = false,
                hasReceivedFpsSample = false,
                negotiatedColorPrimaries = null,
                negotiatedColorTransfer = null,
                gamepadDriverReady = null,
                gamepadStatusMessage = null,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L,
                telemetry = it.telemetry.copy(
                    rttMs = 0f,
                    p95RttMs = 0f,
                    lossPct = 0f,
                    sampleCount = 0
                )
            )
        }
    }

    fun onPathLabelRefreshed(remoteAddr: String) {
        if (remoteAddr.isBlank()) return
        _state.update {
            if (it.connectedAddr == remoteAddr) it else it.copy(connectedAddr = remoteAddr)
        }
    }

    fun onFirstFrameRendered(): Boolean {
        var applied = false
        _state.update {
            if (!it.isConnected) {
                it
            } else {
                applied = true
                if (it.hasFirstFrame && !it.waitingForFrameRecovery && !it.isSessionHandoffReconnecting) {
                    it
                } else {
                    it.copy(
                        hasFirstFrame = true,
                        waitingForFrameRecovery = false,
                        isSessionHandoffReconnecting = false
                    )
                }
            }
        }
        return applied
    }

    fun onFrameWaitTimedOut() {
        _state.update {
            if (it.waitingForFrameRecovery) it else it.copy(waitingForFrameRecovery = true)
        }
    }

    fun clearFrameWaitRecovery() {
        _state.update {
            if (!it.waitingForFrameRecovery) it else it.copy(waitingForFrameRecovery = false)
        }
    }

    fun resetFirstFrame() {
        _state.update {
            if (!it.hasFirstFrame && !it.waitingForFrameRecovery) {
                it
            } else {
                it.copy(hasFirstFrame = false, waitingForFrameRecovery = false)
            }
        }
    }

    fun onDisconnected(preserveFrameForHandoff: Boolean = false) {
        _telemetryState.update {
            it.copy(
                liveFps = 0,
                liveStillActive = false,
                hasReceivedFpsSample = false,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L
            )
        }
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                hasFirstFrame = if (preserveFrameForHandoff) it.hasFirstFrame else false,
                waitingForFrameRecovery = false,
                isSessionHandoffReconnecting = preserveFrameForHandoff,
                statusText = if (preserveFrameForHandoff) {
                    if (WindowsLockUnlockPolicy.isWindowsHost(it.hostOs)) {
                        "正在切换 Windows 桌面会话…"
                    } else {
                        "正在切换桌面会话…"
                    }
                } else {
                    it.statusText
                },
                liveFps = 0,
                liveStillActive = false,
                hasReceivedFpsSample = false,
                micStreamingEnabled = false,
                negotiatedColorPrimaries = null,
                negotiatedColorTransfer = null,
                fileTransferBanner = null,
                pendingIncomingFileOffer = null,
                voiceCapsuleText = null,
                isListeningVoice = false,
                focusNotice = null,
                axInspectSnapshot = null,
                gamepadDriverReady = null,
                gamepadStatusMessage = null,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L
            )
        }
    }

    fun onConnectionError(error: String) {
        _telemetryState.update {
            it.copy(
                liveFps = 0,
                liveStillActive = false,
                hasReceivedFpsSample = false,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L
            )
        }
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                hasFirstFrame = if (it.isSessionHandoffReconnecting) it.hasFirstFrame else false,
                waitingForFrameRecovery = false,
                micStreamingEnabled = false,
                negotiatedColorPrimaries = null,
                negotiatedColorTransfer = null,
                lastError = if (it.isSessionHandoffReconnecting) "" else error,
                fileTransferBanner = null,
                pendingIncomingFileOffer = null,
                voiceCapsuleText = null,
                isListeningVoice = false,
                focusNotice = null,
                axInspectSnapshot = null,
                gamepadDriverReady = null,
                gamepadStatusMessage = null,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L,
                statusText = if (!it.isReconnecting && !it.isSessionHandoffReconnecting) "连接错误: $error" else it.statusText
            )
        }
    }

    fun onAuthRejected(message: String) {
        _telemetryState.update {
            it.copy(
                liveFps = 0,
                liveStillActive = false,
                hasReceivedFpsSample = false,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L
            )
        }
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                hasFirstFrame = false,
                waitingForFrameRecovery = false,
                isReconnecting = false,
                isSessionHandoffReconnecting = false,
                reconnectExhausted = true,
                authRejected = true,
                micStreamingEnabled = false,
                negotiatedColorPrimaries = null,
                negotiatedColorTransfer = null,
                lastError = message,
                fileTransferBanner = null,
                pendingIncomingFileOffer = null,
                voiceCapsuleText = null,
                isListeningVoice = false,
                focusNotice = null,
                axInspectSnapshot = null,
                gamepadDriverReady = null,
                gamepadStatusMessage = null,
                lastPongAtMs = 0L,
                lastRemoteInputAtMs = 0L,
                statusText = message
            )
        }
    }

    fun onAutoReconnectScheduled(
        attempt: Int,
        maxAttempts: Int,
        isSessionHandoff: Boolean = false
    ) {
        _state.update {
            val handoff = isSessionHandoff || it.isSessionHandoffReconnecting
            it.copy(
                isConnected = false,
                isHandshaking = false,
                waitingForFrameRecovery = false,
                isReconnecting = true,
                isSessionHandoffReconnecting = handoff,
                reconnectExhausted = false,
                statusText = if (handoff) {
                    if (WindowsLockUnlockPolicy.isWindowsHost(it.hostOs)) {
                        "正在切换 Windows 桌面会话…"
                    } else {
                        "正在切换桌面会话…"
                    }
                } else {
                    "连接中断，正在自动重连 ($attempt/$maxAttempts)…"
                }
            )
        }
    }

    fun onAutoReconnectExhausted() {
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                waitingForFrameRecovery = false,
                isReconnecting = false,
                isSessionHandoffReconnecting = false,
                reconnectExhausted = true,
                statusText = "连接中断，自动重连失败"
            )
        }
    }

    fun onManualReconnectStarted() {
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                waitingForFrameRecovery = false,
                isReconnecting = true,
                isSessionHandoffReconnecting = false,
                reconnectExhausted = false,
                authRejected = false,
                lastError = "",
                statusText = "正在重新连接…"
            )
        }
    }

    fun onNetworkOffline(message: String = "网络已断开，等待网络恢复…") {
        _telemetryState.update {
            it.copy(
                liveFps = 0,
                liveStillActive = false,
                lastPongAtMs = 0L
            )
        }
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                waitingForFrameRecovery = false,
                isReconnecting = false,
                reconnectExhausted = false,
                liveFps = 0,
                liveStillActive = false,
                lastError = message,
                statusText = message,
                lastPongAtMs = 0L
            )
        }
    }

    fun onNetworkRoamingReconnect(label: String, clearError: Boolean) {
        _state.update {
            it.copy(
                isConnected = false,
                isHandshaking = false,
                waitingForFrameRecovery = false,
                isReconnecting = true,
                reconnectExhausted = false,
                authRejected = false,
                lastError = if (clearError) "" else it.lastError,
                statusText = if (clearError) "$label，正在自动恢复连接…" else "$label，正在快速重连…"
            )
        }
    }

    /**
     * High-frequency video FPS/still tick: mutates ONLY [telemetryState] so [state] never emits
     * and `SessionOverlayLayer` performs ZERO recomposition when the Telemetry HUD is hidden.
     */
    fun onVideoStatsUpdated(fps: Int, stillActive: Boolean) {
        _telemetryState.update {
            if (it.liveFps == fps && it.liveStillActive == stillActive && it.hasReceivedFpsSample) {
                it
            } else {
                it.copy(
                    liveFps = fps,
                    liveStillActive = stillActive,
                    hasReceivedFpsSample = true
                )
            }
        }
    }

    fun onThermalThrottleChanged(throttled: Boolean) {
        _telemetryState.update {
            if (it.thermalThrottled == throttled) it else it.copy(thermalThrottled = throttled)
        }
        _state.update {
            if (it.thermalThrottled == throttled) {
                it
            } else {
                it.copy(
                    thermalThrottled = throttled,
                    telemetry = it.telemetry.copy(thermalThrottled = throttled)
                )
            }
        }
    }

    fun onHostCapabilities(
        hostOs: String,
        audioSupported: Boolean,
        p2pEndpointId: String,
        fileTransferSupported: Boolean
    ) {
        _state.update {
            it.copy(
                hostOs = hostOs.ifBlank { it.hostOs },
                hostAudioSupported = audioSupported,
                hostP2pEndpointId = p2pEndpointId,
                hostFileTransferSupported = fileTransferSupported
            )
        }
    }

    fun onActiveAppChanged(bundleId: String, appName: String, isTerminal: Boolean) {
        _state.update {
            it.copy(
                activeAppBundleId = bundleId,
                activeAppName = appName,
                activeAppIsTerminal = isTerminal
            )
        }
    }

    /**
     * Records a `ControlMessage::Pong` sample on [telemetryState] ONLY (zero [state] emissions).
     * Prefers client-measured round-trip latency `(nowUs - sample.tsUs)` when
     * `tsUs > 0 && nowUs >= tsUs`, falling back to `sample.hostRttUs`.
     */
    fun onPongReceived(sample: PongTelemetrySample, nowUs: Long, receivedAtMs: Long = 0L) {
        val measuredUs = when {
            sample.tsUs > 0L && nowUs >= sample.tsUs && (nowUs - sample.tsUs) <= 60_000_000L ->
                nowUs - sample.tsUs
            sample.hostRttUs > 0L -> sample.hostRttUs
            else -> 0L
        }
        val rttMs = measuredUs / 1000f
        val p95Ms = if (measuredUs > 0L) rttWindow.record(rttMs) else rttWindow.currentP95Ms()
        _telemetryState.update {
            it.copy(
                lastPongAtMs = if (measuredUs > 0L && receivedAtMs > 0L) receivedAtMs else it.lastPongAtMs,
                rttMs = if (measuredUs > 0L) rttMs else it.rttMs,
                p95RttMs = p95Ms,
                hostFps = if (sample.hostFps > 0) sample.hostFps else it.hostFps,
                bitrateKbps = if (sample.bitrateKbps > 0) sample.bitrateKbps else it.bitrateKbps,
                sampleCount = it.sampleCount + 1
            )
        }
    }

    /**
     * Records a 250ms live QUIC transport SRTT sample (`nativeGetTransportRttMs`) on
     * [telemetryState] ONLY — zero [state] emissions, zero full-overlay recomposition.
     */
    fun onTransportRttSample(rttMs: Float, sampleAtMs: Long = 0L) {
        if (!rttMs.isFinite() || rttMs <= 0f) return
        val p95Ms = rttWindow.record(rttMs)
        _telemetryState.update {
            val nextSampleCount = maxOf(1, it.sampleCount)
            val nextLastPong = if (sampleAtMs > it.lastPongAtMs) sampleAtMs else it.lastPongAtMs
            if (it.rttMs == rttMs &&
                it.p95RttMs == p95Ms &&
                it.sampleCount == nextSampleCount &&
                it.lastPongAtMs == nextLastPong
            ) {
                it
            } else {
                it.copy(
                    rttMs = rttMs,
                    p95RttMs = p95Ms,
                    sampleCount = nextSampleCount,
                    lastPongAtMs = nextLastPong
                )
            }
        }
    }

    /**
     * Records transport packet-loss percentage on [telemetryState] ONLY.
     */
    fun onLossPctUpdated(lossPct: Float) {
        if (!lossPct.isFinite()) return
        val clamped = lossPct.coerceIn(0f, 100f)
        _telemetryState.update {
            if (it.lossPct == clamped) it else it.copy(lossPct = clamped)
        }
    }

    fun onRemoteInputSent(nowMs: Long) {
        if (nowMs <= 0L) return
        _telemetryState.update {
            if (it.lastRemoteInputAtMs >= nowMs) it else it.copy(lastRemoteInputAtMs = nowMs)
        }
    }

    fun onAxInspectReceived(snapshot: AxInspectSnapshot) {
        _state.update {
            it.copy(axInspectSnapshot = if (snapshot.hasContent) snapshot else null)
        }
    }

    fun dismissAxInspect() {
        _state.update {
            if (it.axInspectSnapshot == null) it else it.copy(axInspectSnapshot = null)
        }
    }

    fun onIncomingFileOffer(offer: PendingIncomingFileOffer) {
        _state.update { it.copy(pendingIncomingFileOffer = offer) }
    }

    fun clearIncomingFileOffer(transferId: Long? = null) {
        _state.update {
            val currentOffer = it.pendingIncomingFileOffer
            if (currentOffer == null) {
                it
            } else if (transferId == null || currentOffer.transferId == transferId) {
                it.copy(pendingIncomingFileOffer = null)
            } else {
                it
            }
        }
    }

    fun setFileTransferBanner(banner: String?) {
        _state.update { it.copy(fileTransferBanner = banner) }
    }

    fun setFocusNotice(notice: FocusBorrowNotice?) {
        _state.update { it.copy(focusNotice = notice) }
    }

    fun setToast(message: String?) {
        _state.update { it.copy(transientToast = message) }
    }

    fun setAmbientBadge(message: String?) {
        _state.update { it.copy(ambientBadgeText = message) }
    }

    fun setDockExpanded(expanded: Boolean) {
        _state.update {
            it.copy(
                dockExpanded = expanded,
                showShortcutStrip = if (!expanded) false else it.showShortcutStrip
            )
        }
    }

    fun setShowShortcutStrip(show: Boolean) {
        _state.update { it.copy(showShortcutStrip = show) }
    }

    fun toggleShortcutStrip(): Boolean {
        var next = false
        _state.update {
            next = !it.showShortcutStrip
            it.copy(showShortcutStrip = next)
        }
        return next
    }

    fun toggleDirectTouchMode(): Boolean {
        var next = false
        _state.update {
            next = !it.directTouchMode
            it.copy(directTouchMode = next)
        }
        return next
    }

    fun setRelativeMouseForced(forced: Boolean) {
        _state.update {
            if (it.relativeMouseForced == forced) it else it.copy(relativeMouseForced = forced)
        }
    }

    fun toggleRelativeMouseForced(): Boolean {
        var next = false
        _state.update {
            next = !it.relativeMouseForced
            it.copy(relativeMouseForced = next)
        }
        return next
    }

    fun setOrientationMode(mode: SessionOrientationMode): SessionOrientationMode {
        _state.update {
            it.copy(
                orientationMode = mode,
                orientationLocked = mode.blocksHostOrientationSync
            )
        }
        return mode
    }

    fun rotateToOppositeOrientation(): SessionOrientationMode {
        var next = SessionOrientationMode.FORCE_PORTRAIT
        _state.update {
            next = if (it.isPortrait) {
                SessionOrientationMode.FORCE_LANDSCAPE
            } else {
                SessionOrientationMode.FORCE_PORTRAIT
            }
            it.copy(
                orientationMode = next,
                orientationLocked = false
            )
        }
        return next
    }

    fun toggleOrientationLocked(): Boolean {
        var locked = false
        _state.update {
            val nextMode = if (it.orientationMode == SessionOrientationMode.AUTO) {
                SessionOrientationMode.LOCKED
            } else {
                SessionOrientationMode.AUTO
            }
            locked = nextMode.blocksHostOrientationSync
            it.copy(
                orientationMode = nextMode,
                orientationLocked = locked
            )
        }
        return locked
    }

    fun setPortrait(portrait: Boolean) {
        _state.update {
            if (it.isPortrait == portrait) it else it.copy(isPortrait = portrait)
        }
    }

    fun rollbackBlockedOrientation(actualPortrait: Boolean) {
        _state.update {
            it.copy(
                orientationMode = SessionOrientationMode.AUTO,
                orientationLocked = false,
                isPortrait = actualPortrait
            )
        }
    }

    fun setPreferredRefreshHz(hz: Int) {
        _state.update { it.copy(preferredRefreshHz = hz) }
    }

    fun setDisplayPlacement(placement: String) {
        _state.update { it.copy(displayPlacement = placement) }
    }

    fun setVirtualDisplayResolutionMode(mode: VirtualDisplayResolutionMode) {
        _state.update {
            if (it.virtualDisplayResolutionMode == mode) it else it.copy(virtualDisplayResolutionMode = mode)
        }
    }

    fun setCustomVirtualDisplayResolution(resolution: CustomVirtualDisplayResolution) {
        val normalized = resolution.normalized()
        _state.update {
            if (it.customVirtualDisplayResolution == normalized) {
                it
            } else {
                it.copy(customVirtualDisplayResolution = normalized)
            }
        }
    }

    fun setClientCursorEnabled(enabled: Boolean) {
        _state.update { it.copy(clientCursorEnabled = enabled) }
    }

    fun setVideoColorMode(mode: String) {
        _state.update { it.copy(videoColorMode = mode) }
    }

    fun setSwapCtrlAndCmd(enabled: Boolean) {
        _state.update { it.copy(swapCtrlAndCmd = enabled) }
    }

    fun setRemoteAudioEnabled(enabled: Boolean) {
        _state.update { it.copy(remoteAudioEnabled = enabled) }
    }

    fun setUsbTransportMode(mode: UsbTransportMode) {
        _state.update {
            if (it.usbTransportMode == mode) it else it.copy(usbTransportMode = mode)
        }
    }

    fun setMicStreamingEnabled(enabled: Boolean) {
        _state.update {
            if (it.micStreamingEnabled == enabled) it else it.copy(micStreamingEnabled = enabled)
        }
    }

    fun onDisplayColorSpaceChanged(colorPrimaries: String?, colorTransfer: String?) {
        _state.update {
            if (it.negotiatedColorPrimaries == colorPrimaries && it.negotiatedColorTransfer == colorTransfer) {
                it
            } else {
                it.copy(
                    negotiatedColorPrimaries = colorPrimaries,
                    negotiatedColorTransfer = colorTransfer
                )
            }
        }
    }

    fun setTelemetryHudEnabled(enabled: Boolean) {
        _state.update { it.copy(telemetryHudEnabled = enabled) }
    }

    fun setShowWindowsSheet(show: Boolean) {
        _state.update { it.copy(showWindowsSheet = show) }
    }

    fun setShowMoreSheet(show: Boolean, resetSubPage: Boolean = true) {
        _state.update {
            it.copy(
                showMoreSheet = show,
                controlCenterSubPage = if (!show && resetSubPage) ControlCenterSubPage.ROOT else it.controlCenterSubPage,
                controlCenterReturnPage = if (show) null else it.controlCenterReturnPage
            )
        }
    }

    fun setControlCenterSubPage(page: ControlCenterSubPage) {
        _state.update {
            if (it.controlCenterSubPage == page) it else it.copy(controlCenterSubPage = page)
        }
    }

    fun popControlCenterSubPage(): Boolean {
        val currentPage = _state.value.controlCenterSubPage
        if (currentPage == ControlCenterSubPage.ROOT) return false
        _state.update { it.copy(controlCenterSubPage = ControlCenterSubPage.ROOT) }
        return true
    }

    fun openSubSheetFromControlCenter(
        openGesture: Boolean = false,
        openGamepad: Boolean = false,
        openShortcutEditor: Boolean = false
    ) {
        _state.update { cur ->
            val returnPage = if (cur.showMoreSheet) cur.controlCenterSubPage else null
            cur.copy(
                showMoreSheet = false,
                controlCenterReturnPage = returnPage,
                showGestureSettingsSheet = openGesture,
                showGamepadSettingsSheet = openGamepad,
                showShortcutEditorSheet = openShortcutEditor
            )
        }
    }

    fun dismissSubSheetWithControlCenterReturn(
        dismissGesture: Boolean = false,
        dismissGamepad: Boolean = false,
        dismissShortcutEditor: Boolean = false
    ) {
        _state.update { cur ->
            val returnPage = cur.controlCenterReturnPage
            cur.copy(
                showGestureSettingsSheet = if (dismissGesture) false else cur.showGestureSettingsSheet,
                showGamepadSettingsSheet = if (dismissGamepad) false else cur.showGamepadSettingsSheet,
                showShortcutEditorSheet = if (dismissShortcutEditor) false else cur.showShortcutEditorSheet,
                showMoreSheet = returnPage != null || cur.showMoreSheet,
                controlCenterSubPage = returnPage ?: cur.controlCenterSubPage,
                controlCenterReturnPage = null
            )
        }
    }

    fun clearControlCenterReturnPage() {
        _state.update {
            if (it.controlCenterReturnPage == null) it else it.copy(controlCenterReturnPage = null)
        }
    }

    fun setShowShortcutEditorSheet(show: Boolean) {
        _state.update {
            it.copy(
                showShortcutEditorSheet = show,
                controlCenterReturnPage = if (!show) null else it.controlCenterReturnPage
            )
        }
    }

    fun setTouchpadConfig(config: TouchpadTuningConfig) {
        val clean = config.sanitized()
        _state.update {
            if (it.touchpadConfig == clean) it else it.copy(touchpadConfig = clean)
        }
    }

    fun setAutoImeLocked(locked: Boolean) {
        _state.update {
            if (it.autoImeLocked == locked) it else it.copy(autoImeLocked = locked)
        }
    }

    fun setShowGestureSettingsSheet(show: Boolean) {
        _state.update {
            if (it.showGestureSettingsSheet == show) it else it.copy(showGestureSettingsSheet = show)
        }
    }

    fun setThreeFingerRomConflictDetected(detected: Boolean) {
        _state.update {
            if (it.threeFingerRomConflictDetected == detected) it else it.copy(threeFingerRomConflictDetected = detected)
        }
    }

    fun setKeepaliveHealth(health: KeepaliveHealthStatus) {
        _state.update {
            if (it.keepaliveHealth == health) it else it.copy(keepaliveHealth = health)
        }
    }

    fun onGamepadStatusReceived(payload: GamepadStatusPayload) {
        _state.update {
            val nextMessage = payload.message.takeIf { msg -> msg.isNotBlank() }
            if (it.gamepadDriverReady == payload.driverReady && it.gamepadStatusMessage == nextMessage) {
                it
            } else {
                it.copy(
                    gamepadDriverReady = payload.driverReady,
                    gamepadStatusMessage = nextMessage
                )
            }
        }
    }

    fun setConnectedHardwareGamepads(devices: List<ConnectedGamepadUiItem>) {
        _state.update {
            if (it.connectedHardwareGamepads == devices) it else it.copy(connectedHardwareGamepads = devices)
        }
    }

    fun setVirtualGamepadVisible(visible: Boolean, assignedSlot: Int? = if (visible) current.virtualGamepadSlot else null) {
        _state.update {
            it.copy(
                virtualGamepadVisible = visible,
                virtualGamepadSlot = if (visible) assignedSlot else null,
                virtualGamepadEditMode = if (!visible) false else it.virtualGamepadEditMode
            )
        }
    }

    fun setVirtualGamepadSlot(slot: Int?) {
        _state.update {
            if (it.virtualGamepadSlot == slot) it else it.copy(virtualGamepadSlot = slot)
        }
    }

    fun setVirtualGamepadEditMode(editMode: Boolean) {
        _state.update {
            if (it.virtualGamepadEditMode == editMode && (!editMode || it.virtualGamepadVisible)) {
                it
            } else {
                it.copy(
                    virtualGamepadVisible = if (editMode) true else it.virtualGamepadVisible,
                    virtualGamepadEditMode = editMode
                )
            }
        }
    }

    fun setShowGamepadSettingsSheet(show: Boolean) {
        _state.update {
            if (it.showGamepadSettingsSheet == show) it else it.copy(showGamepadSettingsSheet = show)
        }
    }

    fun setVirtualGamepadConfig(config: VirtualGamepadConfig) {
        val clean = config.sanitized()
        _state.update {
            if (it.virtualGamepadConfig == clean) it else it.copy(virtualGamepadConfig = clean)
        }
    }

    fun setGamepadEmulationMode(mode: GamepadEmulationMode) {
        _state.update {
            if (it.gamepadEmulationMode == mode) it else it.copy(gamepadEmulationMode = mode)
        }
    }

    fun setGamepadStickDeadzone(deadzone: Float) {
        val clean = VelaAppPrefs.sanitizeGamepadStickDeadzone(deadzone)
        _state.update {
            if (it.gamepadStickDeadzone == clean) it else it.copy(gamepadStickDeadzone = clean)
        }
    }

    fun setGamepadSwapNintendoButtons(enabled: Boolean) {
        _state.update {
            if (it.gamepadSwapNintendoButtons == enabled) it else it.copy(gamepadSwapNintendoButtons = enabled)
        }
    }

    fun setGamepadRumbleEnabled(enabled: Boolean) {
        _state.update {
            if (it.gamepadRumbleEnabled == enabled) it else it.copy(gamepadRumbleEnabled = enabled)
        }
    }

    fun setGamepadRumbleIntensity(intensity: Float) {
        val clean = VelaAppPrefs.sanitizeGamepadRumbleIntensity(intensity)
        _state.update {
            if (it.gamepadRumbleIntensity == clean) it else it.copy(gamepadRumbleIntensity = clean)
        }
    }

    fun setGamepadPhoneRumbleFallback(enabled: Boolean) {
        _state.update {
            if (it.gamepadPhoneRumbleFallback == enabled) it else it.copy(gamepadPhoneRumbleFallback = enabled)
        }
    }

    fun setVoiceCapsuleText(text: String?) {
        _state.update { it.copy(voiceCapsuleText = text) }
    }

    fun setListeningVoice(listening: Boolean) {
        _state.update { it.copy(isListeningVoice = listening) }
    }

    fun onHostDisplaysUpdate(
        displays: List<HostDisplayOption>,
        activeDisplayId: String,
        virtualSupported: Boolean
    ) {
        _state.update {
            it.copy(
                hostDisplays = displays,
                activeDisplayId = activeDisplayId,
                hostSupportsDisplaySwitch = true,
                hostVirtualDisplaySupported = virtualSupported
            )
        }
    }

    fun updateHostSummaries(summaries: List<SessionHostSummary>) {
        val standby = summaries.count { !it.isActive && it.status == HostSlotStatus.WARM_STANDBY }
        _state.update {
            it.copy(
                connectedHosts = summaries,
                standbyHostCount = standby
            )
        }
    }

    fun projectActiveHostSnapshot(
        hostId: String,
        hostName: String,
        hostOs: String,
        statusText: String,
        lastError: String,
        connectedAddr: String,
        isConnected: Boolean,
        isHandshaking: Boolean = false,
        hasFirstFrame: Boolean,
        waitingForFrameRecovery: Boolean = false,
        isReconnecting: Boolean,
        reconnectExhausted: Boolean,
        authRejected: Boolean,
        hostAudioSupported: Boolean,
        hostP2pEndpointId: String,
        hostFileTransferSupported: Boolean,
        hostDisplays: List<HostDisplayOption>,
        activeDisplayId: String,
        hostSupportsDisplaySwitch: Boolean,
        hostVirtualDisplaySupported: Boolean,
        activeAppBundleId: String,
        activeAppName: String,
        activeAppIsTerminal: Boolean,
        negotiatedColorPrimaries: String?,
        negotiatedColorTransfer: String?,
        remoteAudioEnabled: Boolean,
        rttMs: Float,
        lastPongAtMs: Long = 0L,
        pendingIncomingFileOffer: PendingIncomingFileOffer? = null,
        fileTransferBanner: String? = null
    ) {
        rttWindow.reset()
        if (rttMs > 0f) {
            rttWindow.record(rttMs)
        }
        val p95Now = rttWindow.currentP95Ms()
        _telemetryState.update {
            it.copy(
                liveFps = 0,
                hostFps = 0,
                liveStillActive = false,
                hasReceivedFpsSample = false,
                rttMs = rttMs,
                p95RttMs = p95Now,
                lossPct = 0f,
                sampleCount = if (rttMs > 0f) 1 else 0,
                lastPongAtMs = lastPongAtMs,
                lastRemoteInputAtMs = 0L
            )
        }
        _state.update {
            it.copy(
                activeHostId = hostId,
                hostName = hostName.ifBlank { "My Computer" },
                hostOs = hostOs.ifBlank { "macos" },
                statusText = statusText,
                lastError = lastError,
                connectedAddr = connectedAddr,
                isConnected = isConnected,
                isHandshaking = isHandshaking,
                hasFirstFrame = hasFirstFrame,
                waitingForFrameRecovery = waitingForFrameRecovery,
                isReconnecting = isReconnecting,
                reconnectExhausted = reconnectExhausted,
                authRejected = authRejected,
                liveFps = 0,
                liveStillActive = false,
                hasReceivedFpsSample = false,
                micStreamingEnabled = false,
                fileTransferBanner = fileTransferBanner,
                pendingIncomingFileOffer = pendingIncomingFileOffer,
                voiceCapsuleText = null,
                isListeningVoice = false,
                focusNotice = null,
                axInspectSnapshot = null,
                gamepadDriverReady = null,
                gamepadStatusMessage = null,
                hostAudioSupported = hostAudioSupported,
                hostP2pEndpointId = hostP2pEndpointId,
                hostFileTransferSupported = hostFileTransferSupported,
                hostDisplays = hostDisplays,
                activeDisplayId = activeDisplayId,
                hostSupportsDisplaySwitch = hostSupportsDisplaySwitch,
                hostVirtualDisplaySupported = hostVirtualDisplaySupported,
                activeAppBundleId = activeAppBundleId,
                activeAppName = activeAppName,
                activeAppIsTerminal = activeAppIsTerminal,
                negotiatedColorPrimaries = negotiatedColorPrimaries,
                negotiatedColorTransfer = negotiatedColorTransfer,
                remoteAudioEnabled = remoteAudioEnabled,
                lastPongAtMs = lastPongAtMs,
                lastRemoteInputAtMs = 0L,
                telemetry = it.telemetry.copy(
                    rttMs = rttMs,
                    p95RttMs = p95Now,
                    clientFps = 0,
                    hostFps = 0,
                    lossPct = 0f,
                    stillActive = false,
                    sampleCount = if (rttMs > 0f) 1 else 0
                )
            )
        }
    }

    fun setImeVisible(visible: Boolean) {
        _state.update {
            if (it.imeVisible == visible) it else it.copy(imeVisible = visible)
        }
    }
}

/** A sticky first-frame flag and changes to input metadata are not output events.
 * Old native libraries can report cold-start progress but cannot date the decoded GOP.
 */
internal fun ndkRenderedGopStartNs(stats: LongArray, lastDecoded: Long): Long? {
    if (stats[0] <= lastDecoded) return null
    return stats.getOrNull(7) ?: 0L
}

enum class SwitchTransitionKind {
    HOST_SWITCH,
    DISPLAY_SWITCH
}

data class SwitchTransitionSnapshot(
    val token: Long,
    val targetHostId: String,
    val targetConnectGeneration: Int,
    val kind: SwitchTransitionKind,
    val armedAtMs: Long,
    val outputAfterNs: Long,
    val awaitingDisplayId: String?,
    val baselineWidth: Int,
    val baselineHeight: Int,
    val active: Boolean,
    val timedOut: Boolean
) {
    val blocksRemoteInput: Boolean
        get() = active || timedOut
}

/**
 * Pure JVM-testable monotonic token coordinator for host/display switch transition overlays
 * and frame-wait recovery timeouts.
 *
 * Guarantees:
 * - Every switch transition receives a strictly monotonic `token`.
 * - A rendered-frame callback clears the transition ONLY when `helloAcked == true`,
 *   `hostId == targetHostId`, `connectGeneration == targetConnectGeneration`, AND
 *   `callbackToken == activeToken`. The rendered GOP must have entered the decoder after the switch
 *   (and, for an explicit display request, after HostDisplaysUpdate confirms its target).
 * - On timeout, transitions into an explicit `timedOut = true` recovery state while keeping
 *   remote input blocked (never auto-clearing to operable or faking first-frame rendered).
 */
class SwitchTransitionCoordinator {
    private var nextToken: Long = 0L

    @Volatile
    private var current: SwitchTransitionSnapshot? = null

    val currentToken: Long
        get() = current?.token ?: nextToken

    val activeSnapshot: SwitchTransitionSnapshot?
        get() = current

    val isBlockingInput: Boolean
        get() = current?.blocksRemoteInput == true

    val isActive: Boolean
        get() = current?.active == true

    val isTimedOut: Boolean
        get() = current?.timedOut == true

    @Synchronized
    fun arm(
        targetHostId: String,
        targetConnectGeneration: Int,
        kind: SwitchTransitionKind,
        nowMs: Long,
        outputAfterNs: Long = System.nanoTime(),
        awaitingDisplayId: String? = null,
        baselineWidth: Int = 0,
        baselineHeight: Int = 0
    ): SwitchTransitionSnapshot {
        val token = ++nextToken
        val snap = SwitchTransitionSnapshot(
            token = token,
            targetHostId = targetHostId,
            targetConnectGeneration = targetConnectGeneration,
            kind = kind,
            armedAtMs = nowMs,
            outputAfterNs = outputAfterNs,
            awaitingDisplayId = awaitingDisplayId,
            baselineWidth = baselineWidth,
            baselineHeight = baselineHeight,
            active = true,
            timedOut = false
        )
        current = snap
        return snap
    }

    /**
     * Rebinds the expected `targetConnectGeneration` when a host switch triggers a fresh
     * connect attempt that increments `slot.connectGeneration` immediately after arming.
     */
    @Synchronized
    fun bindTargetGeneration(token: Long, targetHostId: String, newGeneration: Int): Boolean {
        val snap = current ?: return false
        if (snap.token != token || snap.targetHostId != targetHostId) return false
        current = snap.copy(targetConnectGeneration = newGeneration)
        return true
    }

    fun isWaitingForDisplayOutput(token: Long): Boolean {
        val snap = current ?: return false
        return snap.token == token && snap.kind == SwitchTransitionKind.DISPLAY_SWITCH &&
            snap.awaitingDisplayId == null && !snap.timedOut
    }

    @Synchronized
    fun confirmDisplay(hostId: String, generation: Int, displayId: String, nowNs: Long = System.nanoTime()): Boolean {
        val snap = current ?: return false
        if (hostId != snap.targetHostId || generation != snap.targetConnectGeneration ||
            snap.awaitingDisplayId != displayId
        ) return false
        current = snap.copy(awaitingDisplayId = null, outputAfterNs = nowNs)
        return true
    }

    /** CLOCK_MONOTONIC at keyframe ingress fences the feeder backlog, delayed codec output and
     * outgoing P-frames arriving after HostDisplaysUpdate but before the host switches capture.
     * A display switch can reuse resolution, GOP, frame ID and even the host's presentation time.
     */
    @Synchronized
    fun onRenderedFrame(
        hostId: String,
        connectGeneration: Int,
        helloAcked: Boolean,
        gopStartNs: Long,
        callbackToken: Long
    ): Boolean {
        val snap = current ?: return false
        if (!helloAcked || hostId != snap.targetHostId || connectGeneration != snap.targetConnectGeneration ||
            callbackToken != snap.token || snap.awaitingDisplayId != null || gopStartNs <= snap.outputAfterNs
        ) return false
        current = null
        return true
    }

    /**
     * Transitions the matching `(hostId, connectGeneration, token)` into explicit waiting-for-frame
     * recovery state while keeping remote input frozen.
     */
    @Synchronized
    fun onTimeout(hostId: String, connectGeneration: Int, token: Long): Boolean {
        val snap = current ?: return false
        if (!snap.active || snap.token != token) return false
        if (snap.targetHostId != hostId || snap.targetConnectGeneration != connectGeneration) return false
        current = snap.copy(timedOut = true)
        return true
    }

    /**
     * Mints a fresh monotonic token for a user-initiated retry while keeping input frozen.
     */
    @Synchronized
    fun onRetry(nowMs: Long, nowNs: Long = System.nanoTime()): SwitchTransitionSnapshot? {
        val snap = current ?: return null
        val retried = snap.copy(
            token = ++nextToken,
            armedAtMs = nowMs,
            outputAfterNs = nowNs,
            active = true,
            timedOut = false
        )
        current = retried
        return retried
    }

    /**
     * Clears the active transition (e.g. on disconnect, error, or destroy).
     * When [expectedToken] is provided, clears ONLY if it matches the active token.
     */
    @Synchronized
    fun clear(expectedToken: Long? = null): Boolean {
        val snap = current ?: return false
        if (expectedToken != null && snap.token != expectedToken) return false
        current = null
        return true
    }
}

data class PendingDisplaySwitch(
    val hostId: String,
    val targetId: String,
    val requestedLabel: String,
    val requestedAtMs: Long,
    val switchToken: Long? = null
)

sealed interface DisplaySwitchConfirmation {
    data class Confirmed(
        val hostId: String,
        val activeDisplayId: String,
        val resolvedLabel: String
    ) : DisplaySwitchConfirmation

    data class Fallback(
        val hostId: String,
        val requestedTargetId: String,
        val activeDisplayId: String,
        val resolvedLabel: String,
        val switchToken: Long?
    ) : DisplaySwitchConfirmation {
        val isVirtualDisplayFailure: Boolean
            get() = requestedTargetId == "virtual"
    }
}

/**
 * Pure JVM-testable tracker for user-initiated display target switches (`DisplayTargetControl`).
 * Ensures the UI NEVER falsely claims success before the host confirms via `HostDisplaysUpdate`,
 * and surfaces an honest fallback explanation when the host rejects or falls back (e.g. Windows
 * virtual display driver attach failure).
 */
class PendingDisplaySwitchTracker(
    private val timeoutMs: Long = DEFAULT_TIMEOUT_MS
) {
    companion object {
        const val DEFAULT_TIMEOUT_MS = 8_000L
    }

    @Volatile
    private var pending: PendingDisplaySwitch? = null

    val current: PendingDisplaySwitch?
        get() = pending

    @Synchronized
    fun arm(
        hostId: String,
        targetId: String,
        requestedLabel: String,
        nowMs: Long,
        switchToken: Long? = null
    ): PendingDisplaySwitch {
        val cleanTarget = targetId.trim()
        val entry = PendingDisplaySwitch(
            hostId = hostId,
            targetId = cleanTarget,
            requestedLabel = requestedLabel.ifBlank { cleanTarget },
            requestedAtMs = nowMs,
            switchToken = switchToken
        )
        pending = entry
        return entry
    }

    @Synchronized
    fun onHostDisplaysUpdate(
        hostId: String,
        activeDisplayId: String,
        displays: List<HostDisplayOption>,
        nowMs: Long
    ): DisplaySwitchConfirmation? {
        val entry = pending ?: return null
        if (entry.hostId != hostId) return null
        if (nowMs < entry.requestedAtMs || (nowMs - entry.requestedAtMs) > timeoutMs) {
            pending = null
            return null
        }
        val cleanActive = activeDisplayId.trim()
        if (cleanActive.isEmpty()) return null
        pending = null
        val resolvedLabel = displays.firstOrNull { it.id == cleanActive }?.displayLabel
            ?.takeIf { it.isNotBlank() }
            ?: cleanActive
        return if (cleanActive == entry.targetId) {
            DisplaySwitchConfirmation.Confirmed(
                hostId = hostId,
                activeDisplayId = cleanActive,
                resolvedLabel = resolvedLabel
            )
        } else {
            DisplaySwitchConfirmation.Fallback(
                hostId = hostId,
                requestedTargetId = entry.targetId,
                activeDisplayId = cleanActive,
                resolvedLabel = resolvedLabel,
                switchToken = entry.switchToken
            )
        }
    }

    @Synchronized
    fun clear(hostId: String? = null) {
        val entry = pending ?: return
        if (hostId == null || entry.hostId == hostId) {
            pending = null
        }
    }
}

enum class OrientationVerifyOutcomeKind {
    NONE,
    CONFIRMED,
    ESCALATE_FIXED_ORIENTATION,
    BLOCKED_ROLLBACK
}

data class OrientationVerifyOutcome(
    val kind: OrientationVerifyOutcomeKind,
    val expectedPortrait: Boolean = false,
    val actualPortrait: Boolean = false
)

/**
 * Pure JVM-testable verifier for explicit user-requested Activity orientation flips
 * (`转竖屏` / `转横屏`). Confirms rotation only when the OS container/configuration actually
 * changes orientation, escalates once from sensor-hinted orientation (`SENSOR_PORTRAIT` /
 * `SENSOR_LANDSCAPE`) to fixed orientation (`PORTRAIT` / `LANDSCAPE`) when OEM tablet ROMs
 * stall on sensor orientation, and rolls back to [SessionOrientationMode.AUTO] only if the system,
 * desktop windowing, split-screen, or magnetic keyboard dock genuinely blocks rotation.
 */
class OrientationChangeVerifier {
    private var nextToken: Long = 0L
    private var activeToken: Long = 0L
    private var expectedPortrait: Boolean? = null
    private var escalatedFixed: Boolean = false

    val hasPending: Boolean
        get() = expectedPortrait != null

    @Synchronized
    fun begin(expectPortrait: Boolean): Long {
        val token = ++nextToken
        activeToken = token
        expectedPortrait = expectPortrait
        escalatedFixed = false
        return token
    }

    @Synchronized
    fun onConfigurationChanged(actualPortrait: Boolean): OrientationVerifyOutcome {
        val expected = expectedPortrait ?: return OrientationVerifyOutcome(OrientationVerifyOutcomeKind.NONE)
        if (actualPortrait != expected) {
            return OrientationVerifyOutcome(OrientationVerifyOutcomeKind.NONE, expected, actualPortrait)
        }
        expectedPortrait = null
        escalatedFixed = false
        return OrientationVerifyOutcome(
            kind = OrientationVerifyOutcomeKind.CONFIRMED,
            expectedPortrait = expected,
            actualPortrait = actualPortrait
        )
    }

    @Synchronized
    fun onEscalationCheck(token: Long, actualPortrait: Boolean): OrientationVerifyOutcome {
        val expected = expectedPortrait ?: return OrientationVerifyOutcome(OrientationVerifyOutcomeKind.NONE)
        if (token != activeToken) {
            return OrientationVerifyOutcome(OrientationVerifyOutcomeKind.NONE, expected, actualPortrait)
        }
        if (actualPortrait == expected) {
            expectedPortrait = null
            escalatedFixed = false
            return OrientationVerifyOutcome(
                kind = OrientationVerifyOutcomeKind.CONFIRMED,
                expectedPortrait = expected,
                actualPortrait = actualPortrait
            )
        }
        if (escalatedFixed) {
            return OrientationVerifyOutcome(OrientationVerifyOutcomeKind.NONE, expected, actualPortrait)
        }
        escalatedFixed = true
        return OrientationVerifyOutcome(
            kind = OrientationVerifyOutcomeKind.ESCALATE_FIXED_ORIENTATION,
            expectedPortrait = expected,
            actualPortrait = actualPortrait
        )
    }

    @Synchronized
    fun onVerifyTimeout(token: Long, actualPortrait: Boolean): OrientationVerifyOutcome {
        val expected = expectedPortrait ?: return OrientationVerifyOutcome(OrientationVerifyOutcomeKind.NONE)
        if (token != activeToken) {
            return OrientationVerifyOutcome(OrientationVerifyOutcomeKind.NONE, expected, actualPortrait)
        }
        expectedPortrait = null
        escalatedFixed = false
        return if (actualPortrait == expected) {
            OrientationVerifyOutcome(
                kind = OrientationVerifyOutcomeKind.CONFIRMED,
                expectedPortrait = expected,
                actualPortrait = actualPortrait
            )
        } else {
            OrientationVerifyOutcome(
                kind = OrientationVerifyOutcomeKind.BLOCKED_ROLLBACK,
                expectedPortrait = expected,
                actualPortrait = actualPortrait
            )
        }
    }

    @Synchronized
    fun cancel() {
        expectedPortrait = null
        escalatedFixed = false
        nextToken += 1L
        activeToken = nextToken
    }
}
