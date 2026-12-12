package app.vela.android.session

import android.view.Surface
import app.vela.android.MacWindowItem
import app.vela.android.prefs.SavedVelaHost
import app.vela.android.transport.ReconnectBackoff
import app.vela.android.transport.VelaNativeClient

/**
 * Immutable snapshot of the client's desired virtual-display orientation and pixel dimensions.
 * Tracked per host slot so switching back to `"virtual"` (after rotating on a physical monitor
 * or on another host) sends `SetOrientation` strictly before `DisplayTargetControl("virtual")`.
 */
data class VirtualDisplayOrientationSpec(
    val isPortrait: Boolean,
    val pixelWidth: Int,
    val pixelHeight: Int,
    val scale: Int
)

/**
 * Pure-JVM testable transport boundary for one host slot inside [MultiHostSessionHub].
 * Production code wraps a dedicated [VelaNativeClient] per host via [VelaNativeClientTransport].
 */
interface HostSessionTransport<S : Any> {
    fun attachVideoSurface(surface: S): Boolean
    fun detachVideoSurface()
    fun sendVideoStreamControl(paused: Boolean): Boolean
    fun sendDisplayTarget(target: String): Boolean
    fun sendOrientation(portrait: Boolean, width: Int, height: Int, scale: Int): Boolean = false
    fun requestDisplayThumbnails(maxWidth: Int = 960, maxHeight: Int = 960): Boolean = false
    fun sendAudioControl(enabled: Boolean): Boolean
    fun sendAudioMicControl(micEnabled: Boolean): Boolean
    fun requestKeyframe(): Boolean
    fun sendPing(tsUs: Long): Boolean
    fun sendDisconnect(): Boolean
    fun disconnect()
}

/**
 * Production [HostSessionTransport] backed by an independent Rust QUIC/mTLS [VelaNativeClient] handle.
 */
class VelaNativeClientTransport(
    val client: VelaNativeClient
) : HostSessionTransport<Surface> {
    override fun attachVideoSurface(surface: Surface): Boolean = client.attachVideoSurface(surface)
    override fun detachVideoSurface() = client.detachVideoSurface()
    override fun sendVideoStreamControl(paused: Boolean): Boolean = client.sendVideoStreamControl(paused)
    override fun sendDisplayTarget(target: String): Boolean = client.sendDisplayTarget(target)
    override fun sendOrientation(portrait: Boolean, width: Int, height: Int, scale: Int): Boolean =
        client.sendOrientation(portrait, width, height, scale)
    override fun requestDisplayThumbnails(maxWidth: Int, maxHeight: Int): Boolean =
        client.requestDisplayThumbnails(maxWidth, maxHeight)
    override fun sendAudioControl(enabled: Boolean): Boolean = client.sendAudioControl(enabled)
    override fun sendAudioMicControl(micEnabled: Boolean): Boolean = client.sendAudioMicControl(micEnabled)
    override fun requestKeyframe(): Boolean = client.requestKeyframe()
    override fun sendPing(tsUs: Long): Boolean = client.sendPing(tsUs)
    override fun sendDisconnect(): Boolean = client.sendDisconnect()
    override fun disconnect() = client.disconnect()
}

/**
 * Connection identity and persisted preferences for a host slot.
 */
data class HostSessionSpec(
    val hostId: String,
    val hostName: String,
    val hostOs: String = "macos",
    val lanIp: String = "",
    val remoteIp: String = "",
    val port: Int = 47890,
    val fingerprint: String = "",
    val p2pEndpointId: String = "",
    val pairingToken: String = "",
    val rfbUsername: String = "",
    val preferredDisplayTarget: String? = null
) {
    val effectivePreferredDisplayTarget: String
        get() = preferredDisplayTarget?.trim()?.takeIf { it.isNotEmpty() }
            ?: SavedVelaHost.DEFAULT_MOBILE_DISPLAY_TARGET

    val connectEndpoints: List<String>
        get() = buildList {
            val cleanLan = lanIp.trim()
            val cleanRemote = remoteIp.trim()
            if (cleanLan.isNotEmpty()) add("$cleanLan:$port")
            if (cleanRemote.isNotEmpty() && cleanRemote != cleanLan) add("$cleanRemote:$port")
        }

    companion object {
        fun fromSavedHost(host: SavedVelaHost): HostSessionSpec = HostSessionSpec(
            hostId = host.id,
            hostName = host.name,
            hostOs = host.normalizedOs.ifBlank { "macos" },
            lanIp = host.lanIp,
            remoteIp = host.remoteIp,
            port = host.port,
            fingerprint = host.fingerprint,
            p2pEndpointId = host.p2pEndpointId,
            pairingToken = host.pairingToken,
            rfbUsername = host.rfbUsername,
            preferredDisplayTarget = host.preferredDisplayTarget
        )
    }
}

/**
 * Isolated per-host session state owned by [MultiHostSessionHub].
 */
class HostSessionSlot<S : Any>(
    val hostId: String,
    var spec: HostSessionSpec,
    val transport: HostSessionTransport<S>,
    val nativeClient: VelaNativeClient? = null,
    initialAudioEnabled: Boolean = true
) {
    var status: HostSlotStatus = HostSlotStatus.CONNECTING
    var isTransportConnected: Boolean = false
    var connectedAddr: String = ""
    var pendingConnectedLabel: String = ""
    var statusText: String = "正在连接…"
    var lastError: String = ""
    var hasConnectedOnce: Boolean = false
    var helloAcked: Boolean = false
    var hasFirstFrame: Boolean = false
    var reconnectExhausted: Boolean = false
    var authRejected: Boolean = false
    var supportsV06Controls: Boolean = false
    var virtualDisplaySupported: Boolean = true
    var displays: List<HostDisplayOption> = emptyList()
    var activeDisplayId: String = ""
    var preferredDisplayTargetApplied: Boolean = false
    var hostAudioSupported: Boolean = false
    var hostP2pEndpointId: String = spec.p2pEndpointId
    var hostFileTransferSupported: Boolean = false
    var remoteLocked: Boolean = false
    var screenSharingAvailable: Boolean = true
    var rfbSuggestedUsername: String = spec.rfbUsername
    var rttMs: Float = 0f
    var remoteVideoWidth: Int = 0
    var remoteVideoHeight: Int = 0
    var remoteScale: Int = 1
    var negotiatedColorPrimaries: String? = null
    var negotiatedColorTransfer: String? = null
    var activeAppBundleId: String = ""
    var activeAppName: String = ""
    var activeAppIsTerminal: Boolean = false
    var windowsList: List<MacWindowItem> = emptyList()
    var audioEnabled: Boolean = initialAudioEnabled
    @Volatile
    var connectGeneration: Int = 0
    val reconnectBackoff: ReconnectBackoff = ReconnectBackoff(
        jitterFraction = ReconnectBackoff.DEFAULT_JITTER_FRACTION
    )
    @Volatile
    var intentionalDisconnect: Boolean = false
    var surfaceAttached: Boolean = false
    var videoPausedByStandby: Boolean = false
    var lastDisplayThumbnailRequestMs: Long = -1L
    var lastSyncedVirtualSpec: VirtualDisplayOrientationSpec? = null

    val isConnected: Boolean
        get() = helloAcked && (status == HostSlotStatus.ACTIVE || status == HostSlotStatus.WARM_STANDBY)

    val canAttachSurface: Boolean
        get() = isTransportConnected && (status == HostSlotStatus.ACTIVE || status == HostSlotStatus.HANDSHAKING)

    fun toSummary(activeHostId: String?): SessionHostSummary = SessionHostSummary(
        hostId = hostId,
        hostName = spec.hostName,
        hostOs = spec.hostOs,
        status = if (status == HostSlotStatus.HANDSHAKING) {
            if (hasConnectedOnce) HostSlotStatus.RECONNECTING else HostSlotStatus.CONNECTING
        } else {
            status
        },
        isActive = hostId == activeHostId,
        rttMs = rttMs,
        activeDisplayId = activeDisplayId,
        supportsV06Controls = supportsV06Controls,
        displays = if (isConnected && supportsV06Controls) displays else emptyList()
    )
}

/**
 * Result of completing `ControlMessage::HelloAck` on a host slot.
 */
data class HelloAckResult<S : Any>(
    val slot: HostSessionSlot<S>,
    val isActiveSlot: Boolean,
    val connectedLabel: String,
    val attachedNdkSurface: Boolean,
    val pausedForStandby: Boolean
)

/**
 * Result of switching the single active host slot.
 */
data class HostSwitchResult<S : Any>(
    val switched: Boolean,
    val previousHostId: String?,
    val activeHostId: String,
    val activeSlot: HostSessionSlot<S>,
    val attachedNdkSurface: Boolean,
    val switchedDisplayTarget: String? = null
)

/**
 * Result of closing a single host slot.
 */
data class CloseSlotResult<S : Any>(
    val closedHostId: String,
    val closedHostName: String,
    val newActiveSlot: HostSessionSlot<S>?,
    val shouldFinishSession: Boolean
)

/**
 * Result of handling a `ControlMessage::HostDisplaysUpdate` on a slot.
 */
data class DisplaysUpdateResult(
    val isActiveSlot: Boolean,
    val autoSwitchedTarget: String?,
    val pausedForStandby: Boolean
)

/**
 * Multi-host concurrent session coordinator enforcing a strict Single-Owner Active Boundary:
 *
 * - Supports up to [MAX_CONCURRENT_HOSTS] (4) simultaneous mTLS/QUIC connections (e.g. Mac + Windows).
 * - At any instant, ONLY [activeHostId] owns the native `SurfaceView` / `NdkVideoDecoder`,
 *   audio playback, clipboard sync, and input routing (ZERO split-brain, ZERO double decode).
 * - Non-active connected slots stay in Warm Standby: `Surface` detached, `AudioControl(false)`,
 *   and `VideoStreamControl(paused = true)` ONLY when the host advertised v0.6 capability via
 *   `HostDisplaysUpdate` (never sent to legacy v0.5 hosts).
 */
class MultiHostSessionHub<S : Any>(
    private val isSurfaceValid: (S) -> Boolean = { true },
    private val transportFactory: (HostSessionSpec) -> Pair<HostSessionTransport<S>, VelaNativeClient?>
) {
    companion object {
        const val MAX_CONCURRENT_HOSTS = 4
        const val DISPLAY_THUMBNAIL_REQUEST_MIN_INTERVAL_MS = 2_500L

        fun createAndroid(): MultiHostSessionHub<Surface> = MultiHostSessionHub(
            isSurfaceValid = { it.isValid },
            transportFactory = {
                val native = VelaNativeClient()
                VelaNativeClientTransport(native) to native
            }
        )
    }

    private val slotOrder = ArrayList<String>()
    private val slots = LinkedHashMap<String, HostSessionSlot<S>>()

    @Volatile
    var activeHostId: String? = null
        private set

    val activeSlot: HostSessionSlot<S>?
        get() = activeHostId?.let { slots[it] }

    val slotCount: Int
        get() = slots.size

    val standbyCount: Int
        get() = slots.values.count { it.hostId != activeHostId && it.status == HostSlotStatus.WARM_STANDBY }

    fun getSlot(hostId: String): HostSessionSlot<S>? = slots[hostId]

    fun allSlots(): List<HostSessionSlot<S>> = slotOrder.mapNotNull { slots[it] }

    fun isActive(hostId: String): Boolean = hostId == activeHostId

    /**
     * Opens a new slot for [spec] (or returns the existing slot if already open).
     * Returns `null` if [MAX_CONCURRENT_HOSTS] is already reached for a new host.
     */
    fun openOrGetSlot(
        spec: HostSessionSpec,
        initialAudioEnabled: Boolean = true,
        makeActive: Boolean = slots.isEmpty(),
        currentSurface: S? = null
    ): HostSessionSlot<S>? {
        val existing = slots[spec.hostId]
        if (existing != null) {
            existing.spec = spec.copy(
                preferredDisplayTarget = spec.preferredDisplayTarget ?: existing.spec.preferredDisplayTarget
            )
            if (makeActive && activeHostId != existing.hostId) {
                switchToHost(existing.hostId, currentSurface)
            }
            return existing
        }
        if (slots.size >= MAX_CONCURRENT_HOSTS) {
            return null
        }

        val (transport, nativeClient) = transportFactory(spec)
        val slot = HostSessionSlot(
            hostId = spec.hostId,
            spec = spec,
            transport = transport,
            nativeClient = nativeClient,
            initialAudioEnabled = initialAudioEnabled
        )
        slots[spec.hostId] = slot
        slotOrder.add(spec.hostId)

        if (makeActive) {
            val prev = activeSlot
            if (prev != null && prev.hostId != slot.hostId) {
                demoteSlotToStandby(prev)
            }
            activeHostId = slot.hostId
        }
        return slot
    }

    /**
     * Marks a slot transport-connected (`HANDSHAKING`) after mTLS/QUIC handshake succeeds,
     * strictly BEFORE `ControlMessage::Hello` / `HelloAck` completes.
     *
     * Protocol & single-owner invariants:
     * - Keeps `slot.helloAcked = false` and `slot.isConnected = false` until [onSlotHelloAcked].
     * - Allows pre-attaching [currentSurface] for the active slot ONLY so frame #0 IDR is never
     *   dropped on fast LAN/USB links.
     * - NEVER emits `VideoStreamControl`, `AudioControl`, or `RequestKeyframe` before `HelloAck`,
     *   guaranteeing `ControlMessage::Hello` is strictly Stream 0 message #1 even on standby reconnect.
     */
    fun onSlotConnected(
        hostId: String,
        remoteAddr: String,
        connectedLabel: String,
        currentSurface: S? = null,
        attachSurfaceIfActive: Boolean = true,
        connectGeneration: Int? = null
    ): Boolean {
        val slot = slots[hostId] ?: return false
        if (connectGeneration != null && connectGeneration != slot.connectGeneration) {
            return false
        }
        slot.isTransportConnected = true
        slot.connectedAddr = remoteAddr
        slot.pendingConnectedLabel = connectedLabel
        slot.statusText = "正在握手认证…"
        slot.lastError = ""
        slot.reconnectExhausted = false
        slot.authRejected = false
        slot.helloAcked = false
        slot.hasFirstFrame = false
        slot.supportsV06Controls = false
        slot.displays = emptyList()
        slot.activeDisplayId = ""
        slot.videoPausedByStandby = false
        slot.hostAudioSupported = false
        slot.hostFileTransferSupported = false
        slot.negotiatedColorPrimaries = null
        slot.negotiatedColorTransfer = null
        slot.preferredDisplayTargetApplied = false
        slot.lastSyncedVirtualSpec = null
        slot.lastDisplayThumbnailRequestMs = -1L
        slot.status = HostSlotStatus.HANDSHAKING

        return if (hostId == activeHostId) {
            if (attachSurfaceIfActive && currentSurface != null && isSurfaceValid(currentSurface)) {
                val attached = slot.transport.attachVideoSurface(currentSurface)
                slot.surfaceAttached = attached
                attached
            } else {
                false
            }
        } else {
            if (slot.surfaceAttached) {
                slot.transport.detachVideoSurface()
                slot.surfaceAttached = false
            }
            false
        }
    }

    /**
     * Single unified post-`HelloAck` transition promoting a handshaking slot into `ACTIVE`
     * (if active) or `WARM_STANDBY` (if background).
     *
     * Standby video pause (`VideoStreamControl(paused = true)`) is deferred until BOTH
     * `helloAcked == true` AND `supportsV06Controls == true`.
     */
    fun onSlotHelloAcked(
        hostId: String,
        connectGeneration: Int? = null,
        connectedLabel: String? = null,
        currentSurface: S? = null,
        attachSurfaceIfActive: Boolean = false
    ): HelloAckResult<S>? {
        val slot = slots[hostId] ?: return null
        if (connectGeneration != null && connectGeneration != slot.connectGeneration) {
            return null
        }
        if (!slot.isTransportConnected) {
            return null
        }
        slot.helloAcked = true
        slot.hasConnectedOnce = true
        val resolvedLabel = connectedLabel?.takeIf { it.isNotBlank() }
            ?: slot.pendingConnectedLabel.ifBlank { "已连接" }
        slot.statusText = resolvedLabel
        slot.lastError = ""
        slot.reconnectExhausted = false
        slot.authRejected = false

        val isActive = (hostId == activeHostId)
        if (isActive) {
            slot.status = HostSlotStatus.ACTIVE
            slot.videoPausedByStandby = false
            if (attachSurfaceIfActive && !slot.surfaceAttached && currentSurface != null && isSurfaceValid(currentSurface)) {
                slot.surfaceAttached = slot.transport.attachVideoSurface(currentSurface)
            }
            if (slot.hostAudioSupported) {
                slot.transport.sendAudioControl(slot.audioEnabled)
            }
            return HelloAckResult(
                slot = slot,
                isActiveSlot = true,
                connectedLabel = resolvedLabel,
                attachedNdkSurface = slot.surfaceAttached,
                pausedForStandby = false
            )
        }

        slot.status = HostSlotStatus.WARM_STANDBY
        if (slot.surfaceAttached) {
            slot.transport.detachVideoSurface()
            slot.surfaceAttached = false
        }
        var pausedForStandby = false
        if (slot.supportsV06Controls && !slot.videoPausedByStandby) {
            if (slot.transport.sendVideoStreamControl(paused = true)) {
                slot.videoPausedByStandby = true
                pausedForStandby = true
            }
        }
        if (slot.hostAudioSupported) {
            slot.transport.sendAudioControl(false)
        }
        return HelloAckResult(
            slot = slot,
            isActiveSlot = false,
            connectedLabel = resolvedLabel,
            attachedNdkSurface = false,
            pausedForStandby = pausedForStandby
        )
    }

    /**
     * Handles `ControlMessage::HostCapabilities` on a slot. Background slots immediately
     * mute host audio so warm-standby hosts never stream audio over the wire (strictly gated
     * on `helloAcked`).
     */
    fun onHostCapabilities(
        hostId: String,
        hostOs: String,
        audioSupported: Boolean,
        p2pEndpointId: String,
        fileTransferSupported: Boolean
    ): HostSessionSlot<S>? {
        val slot = slots[hostId] ?: return null
        if (hostOs.isNotBlank()) {
            slot.spec = slot.spec.copy(hostOs = hostOs.trim().lowercase())
        }
        slot.hostAudioSupported = audioSupported
        if (p2pEndpointId.isNotBlank()) {
            slot.hostP2pEndpointId = p2pEndpointId
            slot.spec = slot.spec.copy(p2pEndpointId = p2pEndpointId)
        }
        slot.hostFileTransferSupported = fileTransferSupported

        if (audioSupported && slot.helloAcked) {
            if (hostId == activeHostId) {
                slot.transport.sendAudioControl(slot.audioEnabled)
            } else {
                slot.transport.sendAudioControl(false)
            }
        }
        return slot
    }

    /**
     * Handles `ControlMessage::HostDisplaysUpdate` (which also advertises v0.6 capability).
     *
     * - On initial connect (strictly after `HelloAck`), automatically sends
     *   `DisplayTargetControl(preferred)` when the host's saved `preferredDisplayTarget`
     *   (defaulting to `"virtual"` on mobile) differs from [HostDisplaysUpdatePayload.activeDisplayId]
     *   AND exists in [HostDisplaysUpdatePayload.displays].
     * - If the slot is currently in Warm Standby (`helloAcked == true`) and was not yet paused,
     *   immediately sends `VideoStreamControl(paused = true)`.
     */
    fun onHostDisplaysUpdate(
        hostId: String,
        payload: HostDisplaysUpdatePayload
    ): DisplaysUpdateResult? {
        val slot = slots[hostId] ?: return null
        slot.supportsV06Controls = true
        slot.displays = payload.displays
        slot.activeDisplayId = payload.activeDisplayId
        slot.virtualDisplaySupported = payload.virtualSupported

        var autoSwitched: String? = null
        if (slot.helloAcked && !slot.preferredDisplayTargetApplied) {
            slot.preferredDisplayTargetApplied = true
            val preferred = slot.spec.effectivePreferredDisplayTarget
            val targetAvailable = payload.displays.any { it.id == preferred }
            if (preferred != payload.activeDisplayId && targetAvailable) {
                if (slot.transport.sendDisplayTarget(preferred)) {
                    autoSwitched = preferred
                }
            }
        }

        var pausedForStandby = false
        if (slot.helloAcked &&
            hostId != activeHostId &&
            slot.status == HostSlotStatus.WARM_STANDBY &&
            !slot.videoPausedByStandby
        ) {
            if (slot.transport.sendVideoStreamControl(paused = true)) {
                slot.videoPausedByStandby = true
                pausedForStandby = true
            }
        }

        return DisplaysUpdateResult(
            isActiveSlot = hostId == activeHostId,
            autoSwitchedTarget = autoSwitched,
            pausedForStandby = pausedForStandby
        )
    }

    /**
     * Records the virtual-display orientation/size most recently communicated to [hostId]
     * (via `Hello` or `SetOrientation`).
     */
    fun recordSyncedVirtualSpec(hostId: String, spec: VirtualDisplayOrientationSpec) {
        slots[hostId]?.lastSyncedVirtualSpec = spec
    }

    /**
     * Sends `SetOrientation` to [hostId] when it is connected, orientation is unlocked,
     * the effective display target is virtual (or legacy v0.5), and the host's last synced
     * virtual spec differs from [desiredSpec].
     */
    fun syncVirtualOrientationIfNeeded(
        hostId: String,
        desiredSpec: VirtualDisplayOrientationSpec,
        targetDisplayId: String? = null,
        orientationLocked: Boolean = false
    ): Boolean {
        val slot = slots[hostId] ?: return false
        if (!slot.isConnected || orientationLocked) return false
        val effectiveTarget = (targetDisplayId ?: slot.activeDisplayId).trim()
        val isVirtualTarget = !slot.supportsV06Controls || effectiveTarget.isEmpty() || effectiveTarget == "virtual"
        if (!isVirtualTarget) return false
        if (slot.lastSyncedVirtualSpec == desiredSpec) return false
        val sent = slot.transport.sendOrientation(
            portrait = desiredSpec.isPortrait,
            width = desiredSpec.pixelWidth,
            height = desiredSpec.pixelHeight,
            scale = desiredSpec.scale
        )
        if (sent) {
            slot.lastSyncedVirtualSpec = desiredSpec
        }
        return sent
    }

    /**
     * Requests a display target switch on [hostId]. Strictly gated on v0.6 capability so
     * `DisplayTargetControl` is NEVER sent to an older v0.5 host that did not emit
     * `HostDisplaysUpdate`.
     *
     * When switching to `"virtual"` with a non-null [desiredVirtualSpec] and unlocked orientation,
     * sends `SetOrientation` strictly BEFORE `DisplayTargetControl("virtual")` on FIFO Stream 0
     * whenever the host's last synced virtual spec is stale (e.g. phone rotated while on a physical
     * monitor), so the host spawns the virtual display directly in the current orientation on frame 0.
     */
    fun requestDisplayTarget(
        hostId: String,
        targetId: String,
        desiredVirtualSpec: VirtualDisplayOrientationSpec? = null,
        orientationLocked: Boolean = false
    ): Boolean {
        val slot = slots[hostId] ?: return false
        val cleanTarget = targetId.trim()
        if (cleanTarget.isEmpty() || !slot.supportsV06Controls || !slot.isConnected) {
            return false
        }
        if (cleanTarget == "virtual" && desiredVirtualSpec != null && !orientationLocked) {
            syncVirtualOrientationIfNeeded(
                hostId = hostId,
                desiredSpec = desiredVirtualSpec,
                targetDisplayId = "virtual",
                orientationLocked = false
            )
        }
        slot.spec = slot.spec.copy(preferredDisplayTarget = cleanTarget)
        slot.preferredDisplayTargetApplied = true
        val sent = slot.transport.sendDisplayTarget(cleanTarget)
        if (sent) {
            slot.activeDisplayId = cleanTarget
        }
        return sent
    }

    /**
     * Requests on-demand display preview thumbnails from a single connected v0.6 slot,
     * throttled to at most once every [minIntervalMs] ms.
     */
    fun requestDisplayThumbnailsForSlot(
        hostId: String,
        maxWidth: Int = 960,
        maxHeight: Int = 960,
        nowMs: Long = System.currentTimeMillis(),
        minIntervalMs: Long = DISPLAY_THUMBNAIL_REQUEST_MIN_INTERVAL_MS
    ): Boolean {
        val slot = slots[hostId] ?: return false
        if (!slot.isConnected || !slot.supportsV06Controls) return false
        if (slot.lastDisplayThumbnailRequestMs >= 0L &&
            nowMs - slot.lastDisplayThumbnailRequestMs < minIntervalMs
        ) {
            return false
        }
        val sent = slot.transport.requestDisplayThumbnails(maxWidth, maxHeight)
        if (sent) {
            slot.lastDisplayThumbnailRequestMs = nowMs
        }
        return sent
    }

    /**
     * Requests on-demand display preview thumbnails from all connected v0.6 slots
     * (`supportsV06Controls == true`), throttled per slot to once every [minIntervalMs] ms.
     */
    fun requestDisplayThumbnailsFromAllV06Slots(
        maxWidth: Int = 960,
        maxHeight: Int = 960,
        nowMs: Long = System.currentTimeMillis(),
        minIntervalMs: Long = DISPLAY_THUMBNAIL_REQUEST_MIN_INTERVAL_MS
    ): Int {
        var sent = 0
        for (slot in slots.values) {
            if (requestDisplayThumbnailsForSlot(
                    hostId = slot.hostId,
                    maxWidth = maxWidth,
                    maxHeight = maxHeight,
                    nowMs = nowMs,
                    minIntervalMs = minIntervalMs
                )
            ) {
                sent += 1
            }
        }
        return sent
    }

    /**
     * Instant warm-standby switch to [targetHostId]:
     * 1. Detaches surface & pauses outgoing active slot (gating `VideoStreamControl` on v0.6).
     * 2. Binds [activeHostId] to [targetHostId].
     * 3. If incoming slot is connected, attaches [currentSurface] FIRST so the very first IDR
     *    frame lands directly into the bound `AMediaCodec`, then resumes video (if v0.6).
     *    Only sends `RequestKeyframe` for legacy v0.5 hosts (or unpaused slots), since v0.6 hosts
     *    immediately emit a fresh IDR upon `VideoStreamControl(paused = false)`.
     */
    fun switchToHost(
        targetHostId: String,
        currentSurface: S? = null,
        targetDisplayId: String? = null,
        desiredVirtualSpec: VirtualDisplayOrientationSpec? = null,
        orientationLocked: Boolean = false
    ): HostSwitchResult<S>? {
        val target = slots[targetHostId] ?: return null
        val cleanTargetDisplay = targetDisplayId?.trim()?.takeIf { it.isNotEmpty() }
        val previousId = activeHostId
        if (previousId == targetHostId) {
            var switchedDisplayTarget: String? = null
            if (cleanTargetDisplay != null &&
                target.supportsV06Controls &&
                target.isConnected &&
                cleanTargetDisplay != target.activeDisplayId &&
                requestDisplayTarget(
                    hostId = targetHostId,
                    targetId = cleanTargetDisplay,
                    desiredVirtualSpec = desiredVirtualSpec,
                    orientationLocked = orientationLocked
                )
            ) {
                switchedDisplayTarget = cleanTargetDisplay
            }
            return HostSwitchResult(
                switched = false,
                previousHostId = previousId,
                activeHostId = targetHostId,
                activeSlot = target,
                attachedNdkSurface = target.surfaceAttached,
                switchedDisplayTarget = switchedDisplayTarget
            )
        }

        val previous = previousId?.let { slots[it] }
        if (previous != null) {
            demoteSlotToStandby(previous)
        }

        activeHostId = targetHostId
        var attached = false
        var switchedDisplayTarget: String? = null
        if (target.isConnected) {
            target.status = HostSlotStatus.ACTIVE
            if (currentSurface != null && isSurfaceValid(currentSurface)) {
                attached = target.transport.attachVideoSurface(currentSurface)
                target.surfaceAttached = attached
            }
            if (cleanTargetDisplay != null &&
                target.supportsV06Controls &&
                cleanTargetDisplay != target.activeDisplayId
            ) {
                if (cleanTargetDisplay == "virtual" && desiredVirtualSpec != null && !orientationLocked) {
                    syncVirtualOrientationIfNeeded(
                        hostId = targetHostId,
                        desiredSpec = desiredVirtualSpec,
                        targetDisplayId = "virtual",
                        orientationLocked = false
                    )
                }
                target.spec = target.spec.copy(preferredDisplayTarget = cleanTargetDisplay)
                target.preferredDisplayTargetApplied = true
                if (target.transport.sendDisplayTarget(cleanTargetDisplay)) {
                    target.activeDisplayId = cleanTargetDisplay
                    switchedDisplayTarget = cleanTargetDisplay
                }
            }
            val resumedFromStandby = if (target.supportsV06Controls && target.videoPausedByStandby) {
                target.transport.sendVideoStreamControl(paused = false)
                target.videoPausedByStandby = false
                true
            } else {
                false
            }
            if (!target.supportsV06Controls) {
                target.transport.requestKeyframe()
            } else if (!resumedFromStandby && switchedDisplayTarget == null) {
                target.transport.requestKeyframe()
            }
            if (target.hostAudioSupported) {
                target.transport.sendAudioControl(target.audioEnabled)
            }
        } else {
            if (cleanTargetDisplay != null) {
                target.spec = target.spec.copy(preferredDisplayTarget = cleanTargetDisplay)
                target.preferredDisplayTargetApplied = false
            }
            if (target.canAttachSurface && currentSurface != null && isSurfaceValid(currentSurface)) {
                // Transport is up and handshaking: pre-attach surface so frame #0 IDR is never
                // dropped, while sending zero control packets before `HelloAck`.
                attached = target.transport.attachVideoSurface(currentSurface)
                target.surfaceAttached = attached
            }
        }

        return HostSwitchResult(
            switched = true,
            previousHostId = previousId,
            activeHostId = targetHostId,
            activeSlot = target,
            attachedNdkSurface = attached,
            switchedDisplayTarget = switchedDisplayTarget
        )
    }

    /**
     * Attaches [surface] ONLY to the active slot if its transport is connected
     * (either `HANDSHAKING` for frame #0 pre-attach or `ACTIVE`).
     */
    fun attachSurfaceToActive(surface: S): Boolean {
        val slot = activeSlot ?: return false
        if (!slot.canAttachSurface || !isSurfaceValid(surface)) return false
        val attached = slot.transport.attachVideoSurface(surface)
        slot.surfaceAttached = attached
        return attached
    }

    /**
     * Detaches the surface from whichever slot currently holds it (enforcing zero stray holders).
     */
    fun detachAllSurfaces() {
        for (slot in slots.values) {
            if (slot.surfaceAttached) {
                slot.transport.detachVideoSurface()
                slot.surfaceAttached = false
            }
        }
    }

    /**
     * Records a transport disconnect on [hostId]. Resets all per-connection negotiated
     * capabilities (`supportsV06Controls`, `helloAcked`, `videoPausedByStandby`, etc.)
     * while preserving persistent user host preferences (`spec`, `audioEnabled`, `hasConnectedOnce`).
     */
    fun onSlotDisconnected(
        hostId: String,
        authRejected: Boolean = false,
        statusText: String = "连接已断开",
        connectGeneration: Int? = null
    ): HostSessionSlot<S>? {
        val slot = slots[hostId] ?: return null
        if (connectGeneration != null && connectGeneration != slot.connectGeneration) {
            return null
        }
        slot.isTransportConnected = false
        slot.helloAcked = false
        slot.hasFirstFrame = false
        slot.supportsV06Controls = false
        slot.displays = emptyList()
        slot.activeDisplayId = ""
        slot.videoPausedByStandby = false
        slot.hostAudioSupported = false
        slot.hostFileTransferSupported = false
        slot.preferredDisplayTargetApplied = false
        slot.pendingConnectedLabel = ""
        slot.negotiatedColorPrimaries = null
        slot.negotiatedColorTransfer = null
        slot.lastSyncedVirtualSpec = null
        slot.lastDisplayThumbnailRequestMs = -1L
        if (slot.surfaceAttached) {
            slot.transport.detachVideoSurface()
            slot.surfaceAttached = false
        }
        slot.authRejected = authRejected
        slot.status = HostSlotStatus.DISCONNECTED
        slot.statusText = statusText
        if (authRejected) {
            slot.reconnectExhausted = true
        }
        return slot
    }

    /**
     * Closes only [hostId] and smoothly falls back to another connected (or remaining) slot
     * if [hostId] was active. If no slots remain, signals `shouldFinishSession = true`.
     */
    fun closeSlot(
        hostId: String,
        currentSurface: S? = null,
        disconnectTransport: Boolean = true
    ): CloseSlotResult<S>? {
        val closing = slots.remove(hostId) ?: return null
        slotOrder.remove(hostId)
        closing.intentionalDisconnect = true
        if (closing.surfaceAttached) {
            closing.transport.detachVideoSurface()
            closing.surfaceAttached = false
        }
        if (closing.isConnected) {
            closing.transport.sendDisconnect()
        }
        if (disconnectTransport) {
            closing.transport.disconnect()
        }

        if (activeHostId != hostId) {
            return CloseSlotResult(
                closedHostId = hostId,
                closedHostName = closing.spec.hostName,
                newActiveSlot = activeSlot,
                shouldFinishSession = false
            )
        }

        activeHostId = null
        val fallback = slots.values.firstOrNull { it.status == HostSlotStatus.WARM_STANDBY }
            ?: slots.values.firstOrNull { it.isConnected }
            ?: slots.values.firstOrNull { it.status == HostSlotStatus.HANDSHAKING }
            ?: slots.values.firstOrNull()

        if (fallback == null) {
            return CloseSlotResult(
                closedHostId = hostId,
                closedHostName = closing.spec.hostName,
                newActiveSlot = null,
                shouldFinishSession = true
            )
        }

        switchToHost(fallback.hostId, currentSurface)
        return CloseSlotResult(
            closedHostId = hostId,
            closedHostName = closing.spec.hostName,
            newActiveSlot = fallback,
            shouldFinishSession = false
        )
    }

    /**
     * Marks all open slots as intentionally disconnecting, sends `Disconnect` on connected slots,
     * detaches surfaces, and returns the closed slots so callers can tear down native handles on a
     * background teardown executor.
     */
    fun closeAll(disconnectTransportsImmediately: Boolean = true): List<HostSessionSlot<S>> {
        val closed = allSlots()
        for (slot in closed) {
            slot.intentionalDisconnect = true
            if (slot.surfaceAttached) {
                slot.transport.detachVideoSurface()
                slot.surfaceAttached = false
            }
            if (slot.isConnected) {
                slot.transport.sendDisconnect()
            }
            if (disconnectTransportsImmediately) {
                slot.transport.disconnect()
            }
        }
        slots.clear()
        slotOrder.clear()
        activeHostId = null
        return closed
    }

    /**
     * Sends lightweight keepalive `Ping` packets on all warm-standby slots to keep NAT bindings
     * and QUIC connections alive without decoding video.
     */
    fun sendStandbyKeepalivePings(nowUs: Long): Int {
        var sent = 0
        for (slot in slots.values) {
            if (slot.hostId != activeHostId && slot.status == HostSlotStatus.WARM_STANDBY) {
                if (slot.transport.sendPing(nowUs)) {
                    sent += 1
                }
            }
        }
        return sent
    }

    /**
     * Builds the ordered host list for the More sheet and Quick Switcher overlay:
     * active host first, then warm-standby hosts, then connecting/reconnecting/disconnected slots,
     * followed by saved hosts not currently open.
     */
    fun buildHostSummaries(savedHosts: List<SavedVelaHost>): List<SessionHostSummary> {
        val openList = allSlots().map { it.toSummary(activeHostId) }.sortedWith(
            compareBy<SessionHostSummary>(
                { !it.isActive },
                {
                    when (it.status) {
                        HostSlotStatus.ACTIVE -> 0
                        HostSlotStatus.WARM_STANDBY -> 1
                        HostSlotStatus.HANDSHAKING -> 2
                        HostSlotStatus.CONNECTING -> 3
                        HostSlotStatus.RECONNECTING -> 4
                        HostSlotStatus.DISCONNECTED -> 5
                        HostSlotStatus.SAVED -> 6
                    }
                }
            )
        )
        val openIds = openList.mapTo(HashSet(openList.size)) { it.hostId }
        val savedOnly = savedHosts
            .filter { it.id !in openIds && it.hasAnyEndpoint }
            .map { host ->
                SessionHostSummary(
                    hostId = host.id,
                    hostName = host.name,
                    hostOs = host.normalizedOs.ifBlank { "macos" },
                    status = HostSlotStatus.SAVED,
                    isActive = false
                )
            }
        return openList + savedOnly
    }

    private fun demoteSlotToStandby(slot: HostSessionSlot<S>) {
        if (slot.surfaceAttached) {
            slot.transport.detachVideoSurface()
            slot.surfaceAttached = false
        }
        if (slot.isConnected) {
            slot.status = HostSlotStatus.WARM_STANDBY
            if (slot.supportsV06Controls) {
                slot.transport.sendVideoStreamControl(paused = true)
                slot.videoPausedByStandby = true
            }
            if (slot.hostAudioSupported) {
                slot.transport.sendAudioControl(false)
            }
        }
    }
}
