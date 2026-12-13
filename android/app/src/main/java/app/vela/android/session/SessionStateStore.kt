package app.vela.android.session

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
 * Owns all connection, reconnect, HUD/dock, thermal, telemetry, incoming file-offer, and
 * AX inspection transitions behind a single [StateFlow] source of truth.
 */
class SessionStateStore(initialState: SessionUiState = SessionUiState()) {
    private val _state = MutableStateFlow(initialState)
    val state: StateFlow<SessionUiState> = _state.asStateFlow()

    val current: SessionUiState
        get() = _state.value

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
        sessionAutoAcceptFiles: Boolean,
        telemetryHudEnabled: Boolean,
        isPortrait: Boolean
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
                clientCursorEnabled = clientCursorEnabled,
                videoColorMode = videoColorMode,
                swapCtrlAndCmd = swapCtrlAndCmd,
                sessionAutoAcceptFiles = sessionAutoAcceptFiles,
                telemetryHudEnabled = telemetryHudEnabled,
                isPortrait = isPortrait
            )
        }
    }

    fun onInitialConnectAttempt() {
        _state.update {
            it.copy(
                lastError = "",
                reconnectExhausted = false,
                authRejected = false
            )
        }
    }

    fun onInitialConnectFailed(port: Int) {
        _state.update {
            it.copy(
                isConnected = false,
                isReconnecting = false,
                reconnectExhausted = true,
                statusText = if (it.lastError.isEmpty()) {
                    "连接失败：请确认电脑已运行 Vela Host (UDP $port)"
                } else {
                    it.statusText
                }
            )
        }
    }

    fun onConnected(remoteAddr: String, connectedLabel: String) {
        rttWindow.reset()
        _state.update {
            it.copy(
                isConnected = true,
                isReconnecting = false,
                reconnectExhausted = false,
                authRejected = false,
                lastError = "",
                connectedAddr = remoteAddr,
                statusText = connectedLabel,
                negotiatedColorPrimaries = null,
                negotiatedColorTransfer = null,
                telemetry = it.telemetry.copy(
                    rttMs = 0f,
                    p95RttMs = 0f,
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

    fun onFirstFrameRendered() {
        _state.update {
            if (it.hasFirstFrame) it else it.copy(hasFirstFrame = true)
        }
    }

    fun resetFirstFrame() {
        _state.update {
            if (!it.hasFirstFrame) it else it.copy(hasFirstFrame = false)
        }
    }

    fun onDisconnected() {
        _state.update {
            it.copy(
                isConnected = false,
                hasFirstFrame = false,
                micStreamingEnabled = false,
                negotiatedColorPrimaries = null,
                negotiatedColorTransfer = null,
                fileTransferBanner = null,
                pendingIncomingFileOffer = null,
                voiceCapsuleText = null,
                isListeningVoice = false,
                focusNotice = null,
                axInspectSnapshot = null
            )
        }
    }

    fun onConnectionError(error: String) {
        _state.update {
            it.copy(
                isConnected = false,
                hasFirstFrame = false,
                micStreamingEnabled = false,
                negotiatedColorPrimaries = null,
                negotiatedColorTransfer = null,
                lastError = error,
                fileTransferBanner = null,
                pendingIncomingFileOffer = null,
                voiceCapsuleText = null,
                isListeningVoice = false,
                focusNotice = null,
                axInspectSnapshot = null,
                statusText = if (!it.isReconnecting) "连接错误: $error" else it.statusText
            )
        }
    }

    fun onAuthRejected(message: String) {
        _state.update {
            it.copy(
                isConnected = false,
                hasFirstFrame = false,
                isReconnecting = false,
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
                statusText = message
            )
        }
    }

    fun onAutoReconnectScheduled(attempt: Int, maxAttempts: Int) {
        _state.update {
            it.copy(
                isConnected = false,
                isReconnecting = true,
                reconnectExhausted = false,
                statusText = "连接中断，正在自动重连 ($attempt/$maxAttempts)…"
            )
        }
    }

    fun onAutoReconnectExhausted() {
        _state.update {
            it.copy(
                isConnected = false,
                isReconnecting = false,
                reconnectExhausted = true,
                statusText = "连接中断，自动重连失败"
            )
        }
    }

    fun onManualReconnectStarted() {
        _state.update {
            it.copy(
                isReconnecting = true,
                reconnectExhausted = false,
                authRejected = false,
                lastError = "",
                statusText = "正在重新连接…"
            )
        }
    }

    fun onNetworkRoamingReconnect(label: String, clearError: Boolean) {
        _state.update {
            it.copy(
                isReconnecting = true,
                reconnectExhausted = false,
                authRejected = false,
                lastError = if (clearError) "" else it.lastError,
                statusText = if (clearError) "$label，正在自动恢复连接…" else "$label，正在快速重连…"
            )
        }
    }

    fun onVideoStatsUpdated(fps: Int, stillActive: Boolean) {
        _state.update {
            it.copy(
                liveFps = fps,
                liveStillActive = stillActive,
                telemetry = it.telemetry.copy(
                    clientFps = fps,
                    stillActive = stillActive
                )
            )
        }
    }

    fun onThermalThrottleChanged(throttled: Boolean) {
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
     * Records a `ControlMessage::Pong` sample. Prefers client-measured round-trip latency
     * `(nowUs - sample.tsUs)` when `tsUs > 0 && nowUs >= tsUs`, falling back to `sample.hostRttUs`.
     */
    fun onPongReceived(sample: PongTelemetrySample, nowUs: Long) {
        val measuredUs = when {
            sample.tsUs > 0L && nowUs >= sample.tsUs && (nowUs - sample.tsUs) <= 60_000_000L ->
                nowUs - sample.tsUs
            sample.hostRttUs > 0L -> sample.hostRttUs
            else -> 0L
        }
        val rttMs = measuredUs / 1000f
        val p95Ms = if (measuredUs > 0L) rttWindow.record(rttMs) else rttWindow.currentP95Ms()
        _state.update {
            it.copy(
                telemetry = it.telemetry.copy(
                    rttMs = if (measuredUs > 0L) rttMs else it.telemetry.rttMs,
                    p95RttMs = p95Ms,
                    hostFps = if (sample.hostFps > 0) sample.hostFps else it.telemetry.hostFps,
                    bitrateKbps = if (sample.bitrateKbps > 0) sample.bitrateKbps else it.telemetry.bitrateKbps,
                    sampleCount = it.telemetry.sampleCount + 1
                )
            )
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

    fun toggleOrientationLocked(): Boolean {
        var next = false
        _state.update {
            next = !it.orientationLocked
            it.copy(orientationLocked = next)
        }
        return next
    }

    fun setPortrait(portrait: Boolean) {
        _state.update {
            if (it.isPortrait == portrait) it else it.copy(isPortrait = portrait)
        }
    }

    fun setPreferredRefreshHz(hz: Int) {
        _state.update { it.copy(preferredRefreshHz = hz) }
    }

    fun setDisplayPlacement(placement: String) {
        _state.update { it.copy(displayPlacement = placement) }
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

    fun setSessionAutoAcceptFiles(enabled: Boolean) {
        _state.update { it.copy(sessionAutoAcceptFiles = enabled) }
    }

    fun setRemoteAudioEnabled(enabled: Boolean) {
        _state.update { it.copy(remoteAudioEnabled = enabled) }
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

    fun setShowMoreSheet(show: Boolean) {
        _state.update { it.copy(showMoreSheet = show) }
    }

    fun setShowShortcutEditorSheet(show: Boolean) {
        _state.update { it.copy(showShortcutEditorSheet = show) }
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
        hasFirstFrame: Boolean,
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
        pendingIncomingFileOffer: PendingIncomingFileOffer? = null,
        fileTransferBanner: String? = null
    ) {
        rttWindow.reset()
        if (rttMs > 0f) {
            rttWindow.record(rttMs)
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
                hasFirstFrame = hasFirstFrame,
                isReconnecting = isReconnecting,
                reconnectExhausted = reconnectExhausted,
                authRejected = authRejected,
                liveFps = 0,
                liveStillActive = false,
                micStreamingEnabled = false,
                fileTransferBanner = fileTransferBanner,
                pendingIncomingFileOffer = pendingIncomingFileOffer,
                voiceCapsuleText = null,
                isListeningVoice = false,
                focusNotice = null,
                axInspectSnapshot = null,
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
                telemetry = it.telemetry.copy(
                    rttMs = rttMs,
                    p95RttMs = rttWindow.currentP95Ms(),
                    clientFps = 0,
                    hostFps = 0,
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
