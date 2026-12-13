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
    fun closePermanently() = disconnect()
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
    override fun closePermanently() = client.closePermanently()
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
    val preferredDisplayTarget: String? = null,
    val ephemeralLanHints: List<String> = emptyList()
) {
    val effectivePreferredDisplayTarget: String
        get() = preferredDisplayTarget?.trim()?.takeIf { it.isNotEmpty() }
            ?: SavedVelaHost.DEFAULT_MOBILE_DISPLAY_TARGET

    val connectEndpoints: List<String>
        get() = buildList {
            val seen = HashSet<String>()
            fun addHostIp(rawIp: String) {
                val clean = rawIp.trim()
                if (clean.isEmpty()) return
                val ep = if (clean.contains(':') && !clean.startsWith("[")) "[$clean]:$port" else "$clean:$port"
                if (seen.add(ep)) add(ep)
            }
            addHostIp(lanIp)
            for (hint in ephemeralLanHints) {
                val clean = hint.trim()
                if (clean.isEmpty()) continue
                val ep = when {
                    clean.startsWith("[") && clean.contains("]:") -> clean
                    clean.count { it == ':' } == 1 -> clean
                    clean.contains(':') -> "[$clean]:$port"
                    else -> "$clean:$port"
                }
                if (seen.add(ep)) add(ep)
            }
            addHostIp(remoteIp)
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
    @Volatile
    var status: HostSlotStatus = HostSlotStatus.CONNECTING
    @Volatile
    var connectedAddr: String = ""
    @Volatile
    var statusText: String = "正在连接…"
    @Volatile
    var lastError: String = ""
    @Volatile
    var hasConnectedOnce: Boolean = false
    @Volatile
    var helloAcked: Boolean = false
    @Volatile
    var hasFirstFrame: Boolean = false
    @Volatile
    var reconnectExhausted: Boolean = false
    @Volatile
    var authRejected: Boolean = false
    @Volatile
    var supportsV06Controls: Boolean = false
    @Volatile
    var virtualDisplaySupported: Boolean = true
    var displays: List<HostDisplayOption> = emptyList()
    @Volatile
    var activeDisplayId: String = ""
    @Volatile
    var preferredDisplayTargetApplied: Boolean = false
    @Volatile
    var hostAudioSupported: Boolean = false
    @Volatile
    var hostP2pEndpointId: String = spec.p2pEndpointId
    @Volatile
    var hostFileTransferSupported: Boolean = false
    @Volatile
    var remoteLocked: Boolean = false
    @Volatile
    var screenSharingAvailable: Boolean = true
    var rfbSuggestedUsername: String = spec.rfbUsername
    @Volatile
    var rttMs: Float = 0f
    @Volatile
    var remoteVideoWidth: Int = 0
    @Volatile
    var remoteVideoHeight: Int = 0
    var negotiatedColorPrimaries: String? = null
    var negotiatedColorTransfer: String? = null
    var activeAppBundleId: String = ""
    var activeAppName: String = ""
    var activeAppIsTerminal: Boolean = false
    var windowsList: List<MacWindowItem> = emptyList()
    @Volatile
    var audioEnabled: Boolean = initialAudioEnabled
    @Volatile
    var connectGeneration: Int = 0
    val reconnectBackoff: ReconnectBackoff = ReconnectBackoff(
        jitterFraction = ReconnectBackoff.DEFAULT_JITTER_FRACTION
    )
    @Volatile
    var intentionalDisconnect: Boolean = false
    @Volatile
    var surfaceAttached: Boolean = false
    @Volatile
    var videoPausedByStandby: Boolean = false
    @Volatile
    var lastDisplayThumbnailRequestMs: Long = -1L
    @Volatile
    var lastSyncedVirtualSpec: VirtualDisplayOrientationSpec? = null

    val isConnected: Boolean
        get() = status == HostSlotStatus.ACTIVE || status == HostSlotStatus.WARM_STANDBY

    fun toSummary(activeHostId: String?): SessionHostSummary = SessionHostSummary(
        hostId = hostId,
        hostName = spec.hostName,
        hostOs = spec.hostOs,
        status = status,
        isActive = hostId == activeHostId,
        rttMs = rttMs,
        activeDisplayId = activeDisplayId,
        supportsV06Controls = supportsV06Controls
    )
}

/**
 * Result of switching the single active host slot.
 */
data class HostSwitchResult<S : Any>(
    val switched: Boolean,
    val previousHostId: String?,
    val activeHostId: String,
    val activeSlot: HostSessionSlot<S>,
    val attachedNdkSurface: Boolean,
    val resumedFromPausedStandby: Boolean = false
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

    private val hubLock = Any()
    private val slotOrder = ArrayList<String>()
    private val slots = LinkedHashMap<String, HostSessionSlot<S>>()

    @Volatile
    var activeHostId: String? = null
        private set

    val activeSlot: HostSessionSlot<S>?
        get() = synchronized(hubLock) { activeHostId?.let { slots[it] } }

    val slotCount: Int
        get() = synchronized(hubLock) { slots.size }

    val standbyCount: Int
        get() = synchronized(hubLock) {
            val active = activeHostId
            slots.values.count { it.hostId != active && it.status == HostSlotStatus.WARM_STANDBY }
        }

    fun hasAnyConnectedOrReconnectingSlot(): Boolean = synchronized(hubLock) {
        slots.values.any { slot ->
            !slot.intentionalDisconnect && (
                slot.status == HostSlotStatus.ACTIVE ||
                    slot.status == HostSlotStatus.WARM_STANDBY ||
                    slot.status == HostSlotStatus.RECONNECTING ||
                    (slot.status == HostSlotStatus.CONNECTING && slot.hasConnectedOnce)
                )
        }
    }

    fun getSlot(hostId: String): HostSessionSlot<S>? = synchronized(hubLock) { slots[hostId] }

    fun allSlots(): List<HostSessionSlot<S>> = synchronized(hubLock) {
        slotOrder.mapNotNull { slots[it] }
    }

    fun isActive(hostId: String): Boolean = hostId == activeHostId

    /**
     * Opens a new slot for [spec] (or returns the existing slot if already open).
     * Returns `null` if [MAX_CONCURRENT_HOSTS] is already reached for a new host.
     */
    fun openOrGetSlot(
        spec: HostSessionSpec,
        initialAudioEnabled: Boolean = true,
        makeActive: Boolean = slotCount == 0,
        currentSurface: S? = null
    ): HostSessionSlot<S>? {
        var existingSlot: HostSessionSlot<S>? = null
        var shouldSwitchExisting = false
        var createdSlot: HostSessionSlot<S>? = null
        var previousToDemote: HostSessionSlot<S>? = null

        synchronized(hubLock) {
            val existing = slots[spec.hostId]
            if (existing != null) {
                existing.spec = spec.copy(
                    preferredDisplayTarget = spec.preferredDisplayTarget ?: existing.spec.preferredDisplayTarget
                )
                existingSlot = existing
                shouldSwitchExisting = makeActive && activeHostId != existing.hostId
            } else if (slots.size >= MAX_CONCURRENT_HOSTS) {
                return null
            } else {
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
                    val prev = activeHostId?.let { slots[it] }
                    if (prev != null && prev.hostId != slot.hostId) {
                        previousToDemote = prev
                    }
                    activeHostId = slot.hostId
                }
                createdSlot = slot
            }
        }

        if (existingSlot != null) {
            if (shouldSwitchExisting) {
                switchToHost(existingSlot!!.hostId, currentSurface)
            }
            return existingSlot
        }
        previousToDemote?.let { demoteSlotToStandby(it) }
        return createdSlot
    }

    /**
     * Marks a slot connected after mTLS/QUIC handshake succeeds.
     *
     * Enforces single-owner video surface: ONLY the active slot may attach [currentSurface];
     * a background slot enters [HostSlotStatus.WARM_STANDBY] immediately with no surface attached.
     * Standby `VideoStreamControl(paused = true)` is deferred until `HostDisplaysUpdate` arrives
     * post-Hello so Stream 0 message #1 is strictly `ControlMessage::Hello`.
     */
    fun onSlotConnected(
        hostId: String,
        remoteAddr: String,
        connectedLabel: String,
        currentSurface: S? = null,
        attachSurfaceIfActive: Boolean = true
    ): Boolean {
        val slot: HostSessionSlot<S>
        val isActive: Boolean
        val shouldDetachPriorSurface: Boolean

        synchronized(hubLock) {
            slot = slots[hostId] ?: return false
            slot.connectedAddr = remoteAddr
            slot.statusText = connectedLabel
            slot.lastError = ""
            slot.reconnectExhausted = false
            slot.authRejected = false
            slot.helloAcked = false
            slot.remoteLocked = false
            slot.supportsV06Controls = false
            slot.videoPausedByStandby = false
            slot.negotiatedColorPrimaries = null
            slot.negotiatedColorTransfer = null
            slot.preferredDisplayTargetApplied = false

            isActive = (hostId == activeHostId)
            if (isActive) {
                slot.status = HostSlotStatus.ACTIVE
                shouldDetachPriorSurface = false
            } else {
                slot.status = HostSlotStatus.WARM_STANDBY
                shouldDetachPriorSurface = slot.surfaceAttached
                if (shouldDetachPriorSurface) {
                    slot.surfaceAttached = false
                }
            }
        }

        return if (isActive) {
            if (attachSurfaceIfActive && currentSurface != null && isSurfaceValid(currentSurface)) {
                val attached = slot.transport.attachVideoSurface(currentSurface)
                synchronized(hubLock) {
                    slot.surfaceAttached = attached
                }
                attached
            } else {
                false
            }
        } else {
            if (shouldDetachPriorSurface) {
                slot.transport.detachVideoSurface()
            }
            false
        }
    }

    /**
     * Handles `ControlMessage::HostCapabilities` on a slot. Background slots immediately
     * mute host audio so warm-standby hosts never stream audio over the wire.
     */
    fun onHostCapabilities(
        hostId: String,
        hostOs: String,
        audioSupported: Boolean,
        p2pEndpointId: String,
        fileTransferSupported: Boolean
    ): HostSessionSlot<S>? {
        val slot: HostSessionSlot<S>
        val desiredAudioEnabled: Boolean?

        synchronized(hubLock) {
            slot = slots[hostId] ?: return null
            if (hostOs.isNotBlank()) {
                slot.spec = slot.spec.copy(hostOs = hostOs.trim().lowercase())
            }
            slot.hostAudioSupported = audioSupported
            if (p2pEndpointId.isNotBlank()) {
                slot.hostP2pEndpointId = p2pEndpointId
                slot.spec = slot.spec.copy(p2pEndpointId = p2pEndpointId)
            }
            slot.hostFileTransferSupported = fileTransferSupported
            desiredAudioEnabled = if (audioSupported) {
                if (hostId == activeHostId) slot.audioEnabled else false
            } else {
                null
            }
        }

        if (desiredAudioEnabled != null) {
            slot.transport.sendAudioControl(desiredAudioEnabled)
        }
        return slot
    }

    /**
     * Handles `ControlMessage::HostDisplaysUpdate` (which also advertises v0.6 capability).
     *
     * - On initial connect, automatically sends `DisplayTargetControl(preferred)` when the
     *   host's saved `preferredDisplayTarget` (defaulting to `"virtual"` on mobile) differs from
     *   [HostDisplaysUpdatePayload.activeDisplayId] AND exists in [HostDisplaysUpdatePayload.displays].
     * - If the slot is currently in Warm Standby and was not yet paused (e.g. capability arrived
     *   after backgrounding or after standby reconnect), immediately sends `VideoStreamControl(paused = true)`.
     */
    fun onHostDisplaysUpdate(
        hostId: String,
        payload: HostDisplaysUpdatePayload
    ): DisplaysUpdateResult? {
        val slot: HostSessionSlot<S>
        val targetToAutoSwitch: String?
        val shouldPauseStandby: Boolean
        val isActiveSlot: Boolean

        synchronized(hubLock) {
            slot = slots[hostId] ?: return null
            slot.supportsV06Controls = true
            slot.displays = payload.displays
            slot.activeDisplayId = payload.activeDisplayId
            slot.virtualDisplaySupported = payload.virtualSupported

            targetToAutoSwitch = if (!slot.preferredDisplayTargetApplied) {
                slot.preferredDisplayTargetApplied = true
                val preferred = slot.spec.effectivePreferredDisplayTarget
                val targetAvailable = payload.displays.any { it.id == preferred }
                if (preferred != payload.activeDisplayId && targetAvailable) preferred else null
            } else {
                null
            }

            isActiveSlot = (hostId == activeHostId)
            shouldPauseStandby = !isActiveSlot &&
                slot.status == HostSlotStatus.WARM_STANDBY &&
                !slot.videoPausedByStandby
        }

        var autoSwitched: String? = null
        if (targetToAutoSwitch != null && slot.transport.sendDisplayTarget(targetToAutoSwitch)) {
            autoSwitched = targetToAutoSwitch
        }

        var pausedForStandby = false
        if (shouldPauseStandby && slot.transport.sendVideoStreamControl(paused = true)) {
            synchronized(hubLock) {
                if (hostId != activeHostId && slot.status == HostSlotStatus.WARM_STANDBY) {
                    slot.videoPausedByStandby = true
                }
            }
            pausedForStandby = true
        }

        return DisplaysUpdateResult(
            isActiveSlot = isActiveSlot,
            autoSwitchedTarget = autoSwitched,
            pausedForStandby = pausedForStandby
        )
    }

    /**
     * Records the virtual-display orientation/size most recently communicated to [hostId]
     * (via `Hello` or `SetOrientation`).
     */
    fun recordSyncedVirtualSpec(hostId: String, spec: VirtualDisplayOrientationSpec) {
        synchronized(hubLock) {
            slots[hostId]?.lastSyncedVirtualSpec = spec
        }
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
        val slot = synchronized(hubLock) {
            val s = slots[hostId] ?: return false
            if (!s.isConnected || orientationLocked) return false
            val effectiveTarget = (targetDisplayId ?: s.activeDisplayId).trim()
            val isVirtualTarget = !s.supportsV06Controls || effectiveTarget.isEmpty() || effectiveTarget == "virtual"
            if (!isVirtualTarget || s.lastSyncedVirtualSpec == desiredSpec) return false
            s
        }
        val sent = slot.transport.sendOrientation(
            portrait = desiredSpec.isPortrait,
            width = desiredSpec.pixelWidth,
            height = desiredSpec.pixelHeight,
            scale = desiredSpec.scale
        )
        if (sent) {
            synchronized(hubLock) {
                slot.lastSyncedVirtualSpec = desiredSpec
            }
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
        val cleanTarget = targetId.trim()
        if (cleanTarget.isEmpty()) return false
        val slot = synchronized(hubLock) {
            val s = slots[hostId] ?: return false
            if (!s.supportsV06Controls || !s.isConnected) return false
            s
        }
        if (cleanTarget == "virtual" && desiredVirtualSpec != null && !orientationLocked) {
            syncVirtualOrientationIfNeeded(
                hostId = hostId,
                desiredSpec = desiredVirtualSpec,
                targetDisplayId = "virtual",
                orientationLocked = false
            )
        }
        synchronized(hubLock) {
            slot.spec = slot.spec.copy(preferredDisplayTarget = cleanTarget)
            slot.preferredDisplayTargetApplied = true
        }
        val sent = slot.transport.sendDisplayTarget(cleanTarget)
        if (sent) {
            synchronized(hubLock) {
                slot.activeDisplayId = cleanTarget
            }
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
        val slot = synchronized(hubLock) {
            val s = slots[hostId] ?: return false
            if (!s.isConnected || !s.supportsV06Controls) return false
            if (s.lastDisplayThumbnailRequestMs >= 0L &&
                nowMs - s.lastDisplayThumbnailRequestMs < minIntervalMs
            ) {
                return false
            }
            s
        }
        val sent = slot.transport.requestDisplayThumbnails(maxWidth, maxHeight)
        if (sent) {
            synchronized(hubLock) {
                slot.lastDisplayThumbnailRequestMs = nowMs
            }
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
        val snapshot = allSlots()
        var sent = 0
        for (slot in snapshot) {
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
        currentSurface: S? = null
    ): HostSwitchResult<S>? {
        val target: HostSessionSlot<S>
        val previousId: String?
        val previous: HostSessionSlot<S>?
        val targetConnected: Boolean
        val targetSupportsV06: Boolean
        val targetWasPaused: Boolean
        val targetAudioSupported: Boolean
        val targetAudioEnabled: Boolean

        synchronized(hubLock) {
            target = slots[targetHostId] ?: return null
            previousId = activeHostId
            if (previousId == targetHostId) {
                return HostSwitchResult(
                    switched = false,
                    previousHostId = previousId,
                    activeHostId = targetHostId,
                    activeSlot = target,
                    attachedNdkSurface = target.surfaceAttached
                )
            }
            previous = previousId?.let { slots[it] }
            activeHostId = targetHostId
            targetConnected = target.isConnected
            if (targetConnected) {
                target.status = HostSlotStatus.ACTIVE
            }
            targetSupportsV06 = target.supportsV06Controls
            targetWasPaused = target.videoPausedByStandby
            if (targetConnected && targetWasPaused) {
                // Paused standby slots (especially past 30s grace) may cold-restart capture/encoder
                // and take >1200ms to emit their first IDR; clear hasFirstFrame so launch continuity
                // covers SurfaceView seamlessly until a real decoded frame lands.
                target.hasFirstFrame = false
                if (targetSupportsV06) {
                    target.videoPausedByStandby = false
                }
            }
            targetAudioSupported = target.hostAudioSupported
            targetAudioEnabled = target.audioEnabled
        }

        if (previous != null) {
            demoteSlotToStandby(previous)
        }

        var attached = false
        if (targetConnected) {
            if (currentSurface != null && isSurfaceValid(currentSurface)) {
                attached = target.transport.attachVideoSurface(currentSurface)
                synchronized(hubLock) {
                    target.surfaceAttached = attached
                }
            }
            val resumedFromStandby = if (targetSupportsV06 && targetWasPaused) {
                target.transport.sendVideoStreamControl(paused = false)
                true
            } else {
                false
            }
            if (!targetSupportsV06 || !resumedFromStandby) {
                target.transport.requestKeyframe()
            }
            if (targetAudioSupported) {
                target.transport.sendAudioControl(targetAudioEnabled)
            }
        }

        return HostSwitchResult(
            switched = true,
            previousHostId = previousId,
            activeHostId = targetHostId,
            activeSlot = target,
            attachedNdkSurface = attached,
            resumedFromPausedStandby = targetConnected && targetWasPaused
        )
    }

    /**
     * Attaches [surface] ONLY to the active slot if it is connected.
     */
    fun attachSurfaceToActive(surface: S): Boolean {
        val slot = synchronized(hubLock) {
            val s = activeHostId?.let { slots[it] } ?: return false
            if (!s.isConnected || !isSurfaceValid(surface)) return false
            s
        }
        val attached = slot.transport.attachVideoSurface(surface)
        synchronized(hubLock) {
            slot.surfaceAttached = attached
        }
        return attached
    }

    /**
     * Detaches the surface from whichever slot currently holds it (enforcing zero stray holders).
     */
    fun detachAllSurfaces() {
        val toDetach = synchronized(hubLock) {
            slots.values.filter { it.surfaceAttached }.also { list ->
                for (s in list) {
                    s.surfaceAttached = false
                }
            }
        }
        for (slot in toDetach) {
            slot.transport.detachVideoSurface()
        }
    }

    /**
     * Records a transport disconnect on [hostId]. Detaches surface if held, resets v0.6 capability
     * state (`supportsV06Controls = false`), and clears `connectedAddr`.
     */
    fun onSlotDisconnected(hostId: String, authRejected: Boolean = false, statusText: String = "连接已断开"): HostSessionSlot<S>? {
        val slot: HostSessionSlot<S>
        val hadSurface: Boolean

        synchronized(hubLock) {
            slot = slots[hostId] ?: return null
            slot.helloAcked = false
            slot.hasFirstFrame = false
            slot.remoteLocked = false
            slot.supportsV06Controls = false
            slot.connectedAddr = ""
            slot.negotiatedColorPrimaries = null
            slot.negotiatedColorTransfer = null
            slot.videoPausedByStandby = false
            hadSurface = slot.surfaceAttached
            slot.surfaceAttached = false
            slot.authRejected = authRejected
            slot.status = HostSlotStatus.DISCONNECTED
            slot.statusText = statusText
            if (authRejected) {
                slot.reconnectExhausted = true
            }
        }

        if (hadSurface) {
            slot.transport.detachVideoSurface()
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
        val closing: HostSessionSlot<S>
        val hadSurface: Boolean
        val wasConnected: Boolean
        val wasActive: Boolean
        val existingActive: HostSessionSlot<S>?
        val fallback: HostSessionSlot<S>?

        synchronized(hubLock) {
            closing = slots.remove(hostId) ?: return null
            slotOrder.remove(hostId)
            closing.intentionalDisconnect = true
            hadSurface = closing.surfaceAttached
            closing.surfaceAttached = false
            wasConnected = closing.isConnected
            wasActive = (activeHostId == hostId)
            if (wasActive) {
                activeHostId = null
                existingActive = null
                fallback = slots.values.firstOrNull { it.status == HostSlotStatus.WARM_STANDBY }
                    ?: slots.values.firstOrNull { it.isConnected }
                    ?: slots.values.firstOrNull()
            } else {
                existingActive = activeHostId?.let { slots[it] }
                fallback = null
            }
        }

        if (hadSurface) {
            closing.transport.detachVideoSurface()
        }
        if (wasConnected) {
            closing.transport.sendDisconnect()
        }
        if (disconnectTransport) {
            closing.transport.closePermanently()
        }

        if (!wasActive) {
            return CloseSlotResult(
                closedHostId = hostId,
                closedHostName = closing.spec.hostName,
                newActiveSlot = existingActive,
                shouldFinishSession = false
            )
        }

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
        val closed = ArrayList<Triple<HostSessionSlot<S>, Boolean, Boolean>>()
        synchronized(hubLock) {
            for (id in slotOrder) {
                val slot = slots[id] ?: continue
                slot.intentionalDisconnect = true
                val hadSurface = slot.surfaceAttached
                slot.surfaceAttached = false
                val wasConnected = slot.isConnected
                closed.add(Triple(slot, hadSurface, wasConnected))
            }
            slots.clear()
            slotOrder.clear()
            activeHostId = null
        }

        for ((slot, hadSurface, wasConnected) in closed) {
            if (hadSurface) {
                slot.transport.detachVideoSurface()
            }
            if (wasConnected) {
                slot.transport.sendDisconnect()
            }
            if (disconnectTransportsImmediately) {
                slot.transport.closePermanently()
            }
        }
        return closed.map { it.first }
    }

    /**
     * Sends lightweight keepalive `Ping` packets on all warm-standby slots to keep NAT bindings
     * and QUIC connections alive without decoding video.
     */
    fun sendStandbyKeepalivePings(nowUs: Long): Int {
        val standbySlots = synchronized(hubLock) {
            val active = activeHostId
            slots.values.filter { it.hostId != active && it.status == HostSlotStatus.WARM_STANDBY }
        }
        var sent = 0
        for (slot in standbySlots) {
            if (slot.transport.sendPing(nowUs)) {
                sent += 1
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
        val openList = synchronized(hubLock) {
            val active = activeHostId
            slotOrder.mapNotNull { slots[it]?.toSummary(active) }
        }.sortedWith(
            compareBy<SessionHostSummary>(
                { !it.isActive },
                {
                    when (it.status) {
                        HostSlotStatus.ACTIVE -> 0
                        HostSlotStatus.WARM_STANDBY -> 1
                        HostSlotStatus.CONNECTING -> 2
                        HostSlotStatus.RECONNECTING -> 3
                        HostSlotStatus.DISCONNECTED -> 4
                        HostSlotStatus.SAVED -> 5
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
        val hadSurface: Boolean
        val wasConnected: Boolean
        val shouldPauseVideo: Boolean
        val shouldMuteAudio: Boolean

        synchronized(hubLock) {
            hadSurface = slot.surfaceAttached
            slot.surfaceAttached = false
            wasConnected = slot.isConnected
            if (wasConnected) {
                slot.status = HostSlotStatus.WARM_STANDBY
                shouldPauseVideo = slot.supportsV06Controls
                if (shouldPauseVideo) {
                    slot.videoPausedByStandby = true
                }
                shouldMuteAudio = slot.hostAudioSupported
            } else {
                shouldPauseVideo = false
                shouldMuteAudio = false
            }
        }

        if (hadSurface) {
            slot.transport.detachVideoSurface()
        }
        if (shouldPauseVideo) {
            slot.transport.sendVideoStreamControl(paused = true)
        }
        if (shouldMuteAudio) {
            slot.transport.sendAudioControl(false)
        }
    }
}
