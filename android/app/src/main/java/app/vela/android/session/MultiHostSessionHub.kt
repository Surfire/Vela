package app.vela.android.session

import android.view.Surface
import app.vela.android.MacWindowItem
import app.vela.android.prefs.SavedVelaHost
import app.vela.android.transport.ConnectionPathClassifier
import app.vela.android.transport.ReconnectBackoff
import app.vela.android.transport.VelaNativeClient
import app.vela.android.video.RemoteDisplayGeometryState
import app.vela.android.video.StillFrameGuard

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
    val ephemeralLanHints: List<String> = emptyList(),
    val globalIpv6s: List<String> = emptyList()
) {
    val ipv6Ip: String
        get() = globalIpv6s.firstOrNull().orEmpty()

    val hasDirectWanCandidate: Boolean
        get() = globalIpv6s.isNotEmpty() || remoteIp.isNotBlank()

    val effectivePreferredDisplayTarget: String
        get() = preferredDisplayTarget?.trim()?.takeIf { it.isNotEmpty() }
            ?: SavedVelaHost.DEFAULT_MOBILE_DISPLAY_TARGET

    /**
     * Ordered direct QUIC connect candidates fed into `connectEx` alongside USB (auto-prioritized
     * in Rust) and iroh P2P fallback:
     * LAN IPv4 -> ephemeral mDNS LAN hints -> Tailscale / remote IP -> Direct Global IPv6 (`[240e:...]:port`).
     * Keeping Tailscale ahead of raw global IPv6 ensures a healthy Tailscale tunnel is never beaten
     * by a VPN/FlClash-proxied IPv6 route, while zero-VPN 5G still races global IPv6 immediately.
     */
    val connectEndpoints: List<String>
        get() = buildList {
            val seen = HashSet<String>()
            fun addFormatted(raw: String) {
                val ep = ConnectionPathClassifier.formatHostPort(raw, port)
                if (ep.isNotEmpty() && seen.add(ep)) add(ep)
            }
            addFormatted(lanIp)
            for (hint in ephemeralLanHints) {
                addFormatted(hint)
            }
            addFormatted(remoteIp)
            for (v6 in globalIpv6s) {
                val normalized = ConnectionPathClassifier.normalizeGlobalUnicastIpv6(v6) ?: v6.trim()
                if (normalized.isNotEmpty()) {
                    addFormatted(normalized)
                }
            }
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
            preferredDisplayTarget = host.preferredDisplayTarget,
            globalIpv6s = host.globalIpv6s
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
    var isTransportConnected: Boolean = false
    @Volatile
    var connectedAddr: String = ""
    @Volatile
    var pendingConnectedLabel: String = ""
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
    var protocolExtensionVersion: Int = 0
    @Volatile
    var supportsDesktopStateV2: Boolean = false
    @Volatile
    var supportsDisplayGeometryV2: Boolean = false
    @Volatile
    var desktopStateV2: DesktopStateV2Payload? = null
    @Volatile
    var lastDisconnectWasSessionHandoff: Boolean = false
    @Volatile
    var virtualDisplaySupported: Boolean = true
    var displays: List<HostDisplayOption> = emptyList()
    var displayGeometryV2: DisplayGeometryV2Payload? = null
    val remoteDisplayGeometry: RemoteDisplayGeometryState = RemoteDisplayGeometryState()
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
    var lastPongAtMs: Long = 0L
    @Volatile
    var lastInboundTrafficAtMs: Long = 0L

    /**
     * Records verified inbound wire traffic (control JSON, video, still, cursor, audio) ONLY when
     * [generation] matches this slot's active [connectGeneration] and disconnect is not intentional.
     */
    fun recordInboundTraffic(generation: Int, nowMs: Long): Boolean {
        if (intentionalDisconnect || connectGeneration != generation) return false
        if (nowMs > lastInboundTrafficAtMs) {
            lastInboundTrafficAtMs = nowMs
        }
        return true
    }
    @Volatile
    var connectedAtMs: Long = 0L
    @Volatile
    var lastRelayUpgradeAttemptAtMs: Long = 0L
    @Volatile
    var lastRelayUpgradeNetworkEpoch: Long = -1L
    @Volatile
    var remoteVideoWidth: Int = 0
    @Volatile
    var remoteVideoHeight: Int = 0
    var remoteScale: Int = 1
    var negotiatedColorPrimaries: String? = null
    var negotiatedColorTransfer: String? = null
    var activeAppBundleId: String = ""
    var activeAppName: String = ""
    var activeAppIsTerminal: Boolean = false
    var windowsList: List<MacWindowItem> = emptyList()
    @Volatile
    var audioEnabled: Boolean = initialAudioEnabled
    // GOP/frame IDs belong to one transport connection, including while it is on standby.
    // Late callbacks retain the old guard and cannot advance the next connection's IDs.
    internal class Connection(val generation: Int) {
        val stillFrameGuard = StillFrameGuard()
    }
    @Volatile
    internal var connection = Connection(0)
        private set
    var connectGeneration: Int
        get() = connection.generation
        set(value) {
            if (value != connectGeneration) connection = Connection(value)
        }
    val reconnectBackoff: ReconnectBackoff = ReconnectBackoff(
        jitterFraction = ReconnectBackoff.DEFAULT_JITTER_FRACTION
    )
    @Volatile
    var intentionalDisconnect: Boolean = false
    @Volatile
    var surfaceAttachedGeneration: Int? = null

    /**
     * Generation-bound surface lease view: `true` ONLY when a native surface is attached for the
     * slot's current [connectGeneration]. Any generation increment immediately invalidates the
     * lease without requiring an intermediate `onSlotDisconnected` call.
     */
    val surfaceAttached: Boolean
        get() = surfaceAttachedGeneration != null && surfaceAttachedGeneration == connectGeneration

    /**
     * Whether the underlying transport still holds ANY native surface attachment (including a
     * superseded generation) that must be detached on teardown, demotion, or error.
     */
    internal val hasAnySurfaceAttached: Boolean
        get() = surfaceAttachedGeneration != null
    @Volatile
    var videoPausedByStandby: Boolean = false
    @Volatile
    var videoPausedByBackground: Boolean = false
    @Volatile
    var audioMutedByBackground: Boolean = false
    @Volatile
    var lastDisplayThumbnailRequestMs: Long = -1L
    @Volatile
    var lastSyncedVirtualSpec: VirtualDisplayOrientationSpec? = null

    val isConnected: Boolean
        get() = helloAcked && (status == HostSlotStatus.ACTIVE || status == HostSlotStatus.WARM_STANDBY)

    // Keep only timing and connection identity. Never retain the unlock credentials.
    private var unlockSentAtMs: Long? = null
    private var unlockGeneration: Int = 0

    fun onUnlockSubmission(sent: Boolean, nowMs: Long) {
        val locked = when (desktopStateV2?.state) {
            DesktopStateKind.PRE_LOGON, DesktopStateKind.LOCKED -> true
            null -> remoteLocked
            else -> false
        }
        unlockSentAtMs = if (sent && locked && WindowsLockUnlockPolicy.isWindowsHost(spec.hostOs)) {
            nowMs
        } else null
        unlockGeneration = connectGeneration
    }

    fun clearUnlockHandoff() {
        unlockSentAtMs = null
    }

    fun consumeDisconnectKind(reason: String, nowMs: Long): SessionDisconnectClassifier.DisconnectReasonKind {
        val sentAt = unlockSentAtMs
        clearUnlockHandoff()
        val kind = SessionDisconnectClassifier.classify(reason)
        if (kind == SessionDisconnectClassifier.DisconnectReasonKind.AUTH_REJECTED) return kind
        if (intentionalDisconnect || !helloAcked || status != HostSlotStatus.ACTIVE) {
            return SessionDisconnectClassifier.DisconnectReasonKind.STANDARD
        }
        // An old Windows agent may exit before sending its close reason. The usual 20s
        // QUIC idle timeout must still fall inside this one-shot window.
        if (sentAt != null && unlockGeneration == connectGeneration && nowMs - sentAt in 0L..30_000L &&
            SessionDisconnectClassifier.isUnexpectedDisconnect(reason)
        ) return SessionDisconnectClassifier.DisconnectReasonKind.SESSION_HANDOFF
        return kind
    }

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
    val resumedFromPausedStandby: Boolean = false,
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

    private val hubLock = Any()
    private val slotOrder = ArrayList<String>()
    private val slots = LinkedHashMap<String, HostSessionSlot<S>>()
    @Volatile
    private var activityInBackground: Boolean = false

    val isActivityInBackground: Boolean
        get() = activityInBackground

    /**
     * Transitions the hub between foreground (`onStart`, `inBackground = false`) and background /
     * screen-off (`onStop`, `inBackground = true`), orthogonal to multi-host warm standby
     * (`videoPausedByStandby`) and persistent user audio mute (`slot.audioEnabled`).
     *
     * - Entering background (`true`):
     *   - Sends `VideoStreamControl(paused = true)` to the active v0.6+ host so host
     *     capture/encoder enters 30s warm pause -> 0% idle GPU/bandwidth.
     *   - Sends `AudioControl(enabled = false)` when host audio is supported and user-enabled,
     *     setting `audioMutedByBackground = true` only on confirmed send so host WASAPI/Opus
     *     stops immediately instead of streaming over cellular while screen-off.
     * - Returning to foreground (`false`):
     *   - Clears `videoPausedByBackground` (on confirmed send) and emits
     *     `VideoStreamControl(paused = false)` + `RequestKeyframe`.
     *   - Restores `AudioControl(enabled = true)` when `audioMutedByBackground` is set and
     *     `slot.audioEnabled` is still `true` (preserving user-muted state if `false`).
     * - Split-screen / PiP / dialog overlays only fire `onPause()` (not `onStop()`), so live video
     *   and audio stay uninterrupted while visible.
     *
     * Returns `true` when a `VideoStreamControl` transition was emitted to the active host.
     */
    fun setActivityInBackground(
        inBackground: Boolean,
        beforeResumeVideo: (() -> Unit)? = null
    ): Boolean {
        val targetSlot: HostSessionSlot<S>?
        val targetGen: Int
        val shouldPauseVideo: Boolean
        val shouldResumeVideo: Boolean
        val shouldMuteAudio: Boolean
        val shouldRestoreAudio: Boolean

        synchronized(hubLock) {
            activityInBackground = inBackground
            val active = activeHostId?.let { slots[it] }
            targetSlot = active
            targetGen = active?.connectGeneration ?: 0
            if (active == null) {
                shouldPauseVideo = false
                shouldResumeVideo = false
                shouldMuteAudio = false
                shouldRestoreAudio = false
            } else if (inBackground) {
                if (active.isConnected && active.helloAcked && active.supportsV06Controls && active.videoPausedByStandby) {
                    // Active slot's video is already paused on the wire (e.g. a prior foreground
                    // switch unpause failed); transfer ownership to `videoPausedByBackground` so
                    // foreground return automatically retries unpausing without emitting a duplicate
                    // pause packet now.
                    active.videoPausedByStandby = false
                    active.videoPausedByBackground = true
                }
                shouldPauseVideo = active.isConnected &&
                    active.helloAcked &&
                    active.supportsV06Controls &&
                    !active.videoPausedByBackground &&
                    !active.videoPausedByStandby
                shouldResumeVideo = false
                shouldMuteAudio = active.isConnected &&
                    active.helloAcked &&
                    active.hostAudioSupported &&
                    active.audioEnabled &&
                    !active.audioMutedByBackground
                shouldRestoreAudio = false
            } else {
                shouldPauseVideo = false
                shouldResumeVideo = (active.videoPausedByBackground || active.videoPausedByStandby) &&
                    active.isConnected &&
                    active.helloAcked &&
                    active.supportsV06Controls
                shouldMuteAudio = false
                if (active.audioMutedByBackground) {
                    if (active.isConnected &&
                        active.helloAcked &&
                        active.hostAudioSupported &&
                        active.audioEnabled
                    ) {
                        shouldRestoreAudio = true
                    } else {
                        // Slot disconnected or user muted while backgrounded: clear flag without
                        // enabling host audio.
                        active.audioMutedByBackground = false
                        shouldRestoreAudio = false
                    }
                } else {
                    shouldRestoreAudio = false
                }
            }
        }

        val slot = targetSlot ?: return false
        var videoTransitioned = false
        if (shouldPauseVideo) {
            if (slot.transport.sendVideoStreamControl(paused = true)) {
                reconcileActiveVideoPauseStateAfterSend(
                    slot = slot,
                    targetGen = targetGen,
                    sentPaused = true
                )
                videoTransitioned = true
            }
        } else if (shouldResumeVideo) {
            // Bind any still-valid Surface BEFORE telling host to unpause so the very first
            // post-resume IDR lands directly into an attached decoder (no black screen on wake).
            beforeResumeVideo?.invoke()
            if (slot.transport.sendVideoStreamControl(paused = false)) {
                val stillForeground = reconcileActiveVideoPauseStateAfterSend(
                    slot = slot,
                    targetGen = targetGen,
                    sentPaused = false,
                    clearFirstFrameOnResume = true
                )
                if (stillForeground) {
                    slot.transport.requestKeyframe()
                }
                videoTransitioned = true
            }
        }

        if (shouldMuteAudio) {
            if (slot.transport.sendAudioControl(false)) {
                reconcileActiveAudioStateAfterSend(
                    slot = slot,
                    targetGen = targetGen,
                    sentEnabled = false
                )
            }
        } else if (shouldRestoreAudio) {
            if (slot.transport.sendAudioControl(true)) {
                reconcileActiveAudioStateAfterSend(
                    slot = slot,
                    targetGen = targetGen,
                    sentEnabled = true
                )
            }
        }

        return videoTransitioned
    }

    /**
     * Lock-protected foreground recovery helper called by `SessionActivity.onResume()`,
     * `retryWaitingForFrame()`, and `scheduleSurfaceResumeRetries()` when a previous foreground
     * unpause (`VideoStreamControl(paused = false)`) or audio restore (`AudioControl(enabled = true)`)
     * failed transiently. Never mutates pause/mute flags outside `hubLock` or before wire confirm.
     *
     * Returns `true` if a `VideoStreamControl(paused = false)` retry was confirmed sent.
     */
    fun retryActiveForegroundMediaResume(
        hostId: String? = null,
        generation: Int? = null
    ): Boolean {
        val slot: HostSessionSlot<S>
        val targetGen: Int
        val needVideoResume: Boolean
        val needAudioRestore: Boolean

        synchronized(hubLock) {
            if (activityInBackground) return false
            val active = activeHostId?.let { slots[it] } ?: return false
            if (hostId != null && active.hostId != hostId) return false
            if (generation != null && active.connectGeneration != generation) return false
            if (!active.isConnected || !active.helloAcked) return false
            slot = active
            targetGen = active.connectGeneration
            needVideoResume = active.supportsV06Controls &&
                (active.videoPausedByBackground || active.videoPausedByStandby)
            if (active.audioMutedByBackground) {
                if (active.hostAudioSupported && active.audioEnabled) {
                    needAudioRestore = true
                } else {
                    active.audioMutedByBackground = false
                    needAudioRestore = false
                }
            } else {
                needAudioRestore = false
            }
        }

        var videoResumed = false
        if (needVideoResume && slot.transport.sendVideoStreamControl(paused = false)) {
            reconcileActiveVideoPauseStateAfterSend(
                slot = slot,
                targetGen = targetGen,
                sentPaused = false,
                clearFirstFrameOnResume = false
            )
            videoResumed = true
        }
        if (needAudioRestore && slot.transport.sendAudioControl(true)) {
            reconcileActiveAudioStateAfterSend(
                slot = slot,
                targetGen = targetGen,
                sentEnabled = true
            )
        }
        return videoResumed
    }

    /**
     * Reconciles `videoPausedByBackground`/`videoPausedByStandby` after a wire
     * `VideoStreamControl(paused = sentPaused)` succeeds outside `hubLock`. If `activityInBackground`
     * flipped concurrently while the wire send was in flight (TOCTOU between network callback thread
     * and UI lifecycle thread), immediately emits the compensating `VideoStreamControl` so host
     * stream state never diverges permanently from Activity visibility.
     *
     * Returns `true` when the wire state matches the current foreground (`!sentPaused && !activityInBackground`).
     */
    private fun reconcileActiveVideoPauseStateAfterSend(
        slot: HostSessionSlot<S>,
        targetGen: Int,
        sentPaused: Boolean,
        clearFirstFrameOnResume: Boolean = false
    ): Boolean {
        var needCompensatingPaused: Boolean? = null
        synchronized(hubLock) {
            if (slot.hostId != activeHostId ||
                slot.connectGeneration != targetGen ||
                !slot.isConnected
            ) {
                return false
            }
            if (sentPaused) {
                slot.videoPausedByBackground = true
                slot.videoPausedByStandby = false
                if (!activityInBackground) {
                    needCompensatingPaused = false
                }
            } else {
                slot.videoPausedByBackground = false
                slot.videoPausedByStandby = false
                if (!activityInBackground) {
                    if (clearFirstFrameOnResume) {
                        slot.hasFirstFrame = false
                    }
                    return true
                }
                needCompensatingPaused = true
            }
        }
        val compensating = needCompensatingPaused ?: return false
        if (slot.transport.sendVideoStreamControl(paused = compensating)) {
            var resumedToForeground = false
            synchronized(hubLock) {
                if (slot.hostId == activeHostId &&
                    slot.connectGeneration == targetGen &&
                    slot.isConnected
                ) {
                    if (compensating) {
                        slot.videoPausedByBackground = true
                        slot.videoPausedByStandby = false
                    } else {
                        slot.videoPausedByBackground = false
                        slot.videoPausedByStandby = false
                        slot.hasFirstFrame = false
                        resumedToForeground = !activityInBackground
                    }
                }
            }
            if (resumedToForeground) {
                slot.transport.requestKeyframe()
            }
            return resumedToForeground
        }
        return false
    }

    /**
     * Reconciles `audioMutedByBackground` after a wire `AudioControl(enabled = sentEnabled)`
     * succeeds outside `hubLock`. If `activityInBackground` or `slot.audioEnabled` flipped
     * concurrently while the send was in flight, records the truthful wire state first and emits
     * the compensating `AudioControl` packet immediately so host WASAPI/Opus stays synchronized.
     */
    private fun reconcileActiveAudioStateAfterSend(
        slot: HostSessionSlot<S>,
        targetGen: Int,
        sentEnabled: Boolean
    ) {
        var compensatingEnabled: Boolean? = null
        synchronized(hubLock) {
            if (slot.hostId != activeHostId ||
                slot.connectGeneration != targetGen ||
                !slot.isConnected
            ) {
                return
            }
            val wantEnabled = !activityInBackground && slot.audioEnabled && slot.hostAudioSupported
            slot.audioMutedByBackground = !sentEnabled && slot.audioEnabled && slot.hostAudioSupported
            if (sentEnabled != wantEnabled) {
                compensatingEnabled = wantEnabled
            }
        }
        val comp = compensatingEnabled ?: return
        if (slot.transport.sendAudioControl(comp)) {
            synchronized(hubLock) {
                if (slot.hostId == activeHostId &&
                    slot.connectGeneration == targetGen &&
                    slot.isConnected
                ) {
                    slot.audioMutedByBackground = !comp && slot.audioEnabled && slot.hostAudioSupported
                }
            }
        }
    }

    /**
     * Updates the user's audio mute preference on the active slot while respecting the background
     * audio suppression boundary: while `activityInBackground` is `true`, never sends
     * `AudioControl(enabled = true)` to the host, recording `audioMutedByBackground = true` so
     * foreground return enables host audio cleanly.
     */
    fun setActiveAudioEnabled(enabled: Boolean): Boolean {
        val slot: HostSessionSlot<S>
        val effectiveEnabled: Boolean
        val targetGen: Int
        val alreadyHostMutedInBackground: Boolean
        synchronized(hubLock) {
            slot = activeHostId?.let { slots[it] } ?: return false
            targetGen = slot.connectGeneration
            val wasEnabled = slot.audioEnabled
            slot.audioEnabled = enabled
            effectiveEnabled = enabled && !activityInBackground
            if (!enabled) {
                slot.audioMutedByBackground = false
                alreadyHostMutedInBackground = false
            } else if (activityInBackground &&
                !wasEnabled &&
                slot.isConnected &&
                slot.helloAcked &&
                slot.hostAudioSupported
            ) {
                // Host audio is already disabled from prior user mute; transfer ownership to
                // background suppression without relying on a redundant wire send.
                slot.audioMutedByBackground = true
                alreadyHostMutedInBackground = true
            } else {
                alreadyHostMutedInBackground = false
            }
        }
        if (alreadyHostMutedInBackground) {
            reconcileActiveAudioStateAfterSend(slot, targetGen, sentEnabled = false)
            return true
        }
        val sent = slot.transport.sendAudioControl(effectiveEnabled)
        if (sent) {
            reconcileActiveAudioStateAfterSend(slot, targetGen, sentEnabled = effectiveEnabled)
        }
        return sent
    }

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
                    ((slot.status == HostSlotStatus.CONNECTING || slot.status == HostSlotStatus.HANDSHAKING) && slot.hasConnectedOnce)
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
                    preferredDisplayTarget = spec.preferredDisplayTarget ?: existing.spec.preferredDisplayTarget,
                    globalIpv6s = spec.globalIpv6s.ifEmpty { existing.spec.globalIpv6s }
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
        val slot: HostSessionSlot<S>
        val isActive: Boolean
        val shouldDetachPriorSurface: Boolean
        val attachGeneration: Int

        synchronized(hubLock) {
            slot = slots[hostId] ?: return false
            if (connectGeneration != null && connectGeneration != slot.connectGeneration) {
                return false
            }
            attachGeneration = slot.connectGeneration
            slot.isTransportConnected = true
            slot.connectedAddr = remoteAddr
            slot.pendingConnectedLabel = connectedLabel
            slot.statusText = "正在握手认证…"
            slot.lastError = ""
            slot.reconnectExhausted = false
            slot.authRejected = false
            slot.helloAcked = false
            slot.hasFirstFrame = false
            slot.remoteLocked = false
            slot.supportsV06Controls = false
            slot.protocolExtensionVersion = 0
            slot.supportsDesktopStateV2 = false
            slot.supportsDisplayGeometryV2 = false
            slot.desktopStateV2 = null
            slot.displays = emptyList()
            slot.displayGeometryV2 = null
            slot.remoteDisplayGeometry.reset()
            slot.activeDisplayId = ""
            slot.videoPausedByStandby = false
            slot.videoPausedByBackground = false
            slot.audioMutedByBackground = false
            slot.hostAudioSupported = false
            slot.hostFileTransferSupported = false
            slot.negotiatedColorPrimaries = null
            slot.negotiatedColorTransfer = null
            slot.preferredDisplayTargetApplied = false
            slot.lastSyncedVirtualSpec = null
            slot.lastDisplayThumbnailRequestMs = -1L
            slot.lastPongAtMs = 0L
            slot.lastInboundTrafficAtMs = 0L
            slot.status = HostSlotStatus.HANDSHAKING

            isActive = (hostId == activeHostId)
            shouldDetachPriorSurface = !isActive && slot.hasAnySurfaceAttached
            // A freshly connected transport handle never inherits the previous handle's
            // native ANativeWindow; always clear `surfaceAttachedGeneration` until explicitly attached.
            slot.surfaceAttachedGeneration = null
        }

        return if (isActive) {
            if (!activityInBackground && attachSurfaceIfActive && currentSurface != null && isSurfaceValid(currentSurface)) {
                val rawAttached = slot.transport.attachVideoSurface(currentSurface)
                var rollbackStaleAttach = false
                val attached = synchronized(hubLock) {
                    if (rawAttached &&
                        slot.connectGeneration == attachGeneration &&
                        hostId == activeHostId &&
                        slot.canAttachSurface
                    ) {
                        slot.surfaceAttachedGeneration = attachGeneration
                        true
                    } else {
                        if (rawAttached) rollbackStaleAttach = true
                        if (slot.surfaceAttachedGeneration == attachGeneration) {
                            slot.surfaceAttachedGeneration = null
                        }
                        false
                    }
                }
                if (rollbackStaleAttach) {
                    slot.transport.detachVideoSurface()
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
        val slot: HostSessionSlot<S>
        val resolvedLabel: String
        val isActive: Boolean
        val alreadyAttached: Boolean
        val shouldAttachActiveSurface: Boolean
        val shouldSendActiveAudio: Boolean
        val activeAudioEnabled: Boolean
        val shouldDetachStandbySurface: Boolean
        val shouldPauseStandby: Boolean
        val shouldPauseActiveForBackground: Boolean
        val shouldMuteStandbyAudio: Boolean
        val attachGeneration: Int

        synchronized(hubLock) {
            slot = slots[hostId] ?: return null
            if (connectGeneration != null && connectGeneration != slot.connectGeneration) {
                return null
            }
            if (!slot.isTransportConnected) {
                return null
            }
            attachGeneration = slot.connectGeneration
            slot.helloAcked = true
            slot.hasConnectedOnce = true
            resolvedLabel = connectedLabel?.takeIf { it.isNotBlank() }
                ?: slot.pendingConnectedLabel.ifBlank { "已连接" }
            slot.statusText = resolvedLabel
            slot.lastError = ""
            slot.reconnectExhausted = false
            slot.authRejected = false

            isActive = (hostId == activeHostId)
            if (isActive) {
                slot.status = HostSlotStatus.ACTIVE
                slot.videoPausedByStandby = false
                alreadyAttached = slot.surfaceAttached
                shouldAttachActiveSurface = !activityInBackground &&
                    attachSurfaceIfActive && !slot.surfaceAttached &&
                    currentSurface != null && isSurfaceValid(currentSurface)
                shouldSendActiveAudio = slot.hostAudioSupported
                activeAudioEnabled = if (activityInBackground) false else slot.audioEnabled
                shouldDetachStandbySurface = false
                shouldPauseStandby = false
                shouldPauseActiveForBackground = activityInBackground &&
                    slot.supportsV06Controls &&
                    !slot.videoPausedByBackground
                shouldMuteStandbyAudio = false
            } else {
                slot.status = HostSlotStatus.WARM_STANDBY
                alreadyAttached = false
                shouldAttachActiveSurface = false
                shouldSendActiveAudio = false
                activeAudioEnabled = false
                shouldDetachStandbySurface = slot.hasAnySurfaceAttached
                if (shouldDetachStandbySurface) {
                    slot.surfaceAttachedGeneration = null
                }
                shouldPauseStandby = slot.supportsV06Controls && !slot.videoPausedByStandby
                shouldPauseActiveForBackground = false
                shouldMuteStandbyAudio = slot.hostAudioSupported
            }
        }

        if (isActive) {
            var attached = alreadyAttached
            if (shouldAttachActiveSurface && currentSurface != null) {
                val rawAttached = slot.transport.attachVideoSurface(currentSurface)
                var rollbackStaleAttach = false
                attached = synchronized(hubLock) {
                    if (rawAttached &&
                        slot.connectGeneration == attachGeneration &&
                        hostId == activeHostId &&
                        slot.canAttachSurface &&
                        !activityInBackground
                    ) {
                        slot.surfaceAttachedGeneration = attachGeneration
                        true
                    } else {
                        if (rawAttached) rollbackStaleAttach = true
                        if (slot.surfaceAttachedGeneration == attachGeneration) {
                            slot.surfaceAttachedGeneration = null
                        }
                        false
                    }
                }
                if (rollbackStaleAttach) {
                    slot.transport.detachVideoSurface()
                }
            }
            if (shouldPauseActiveForBackground && slot.transport.sendVideoStreamControl(paused = true)) {
                reconcileActiveVideoPauseStateAfterSend(
                    slot = slot,
                    targetGen = attachGeneration,
                    sentPaused = true
                )
            }
            if (shouldSendActiveAudio && slot.transport.sendAudioControl(activeAudioEnabled)) {
                reconcileActiveAudioStateAfterSend(
                    slot = slot,
                    targetGen = attachGeneration,
                    sentEnabled = activeAudioEnabled
                )
            }
            return HelloAckResult(
                slot = slot,
                isActiveSlot = true,
                connectedLabel = resolvedLabel,
                attachedNdkSurface = attached,
                pausedForStandby = false
            )
        }

        if (shouldDetachStandbySurface) {
            slot.transport.detachVideoSurface()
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
        if (shouldMuteStandbyAudio) {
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
        val slot: HostSessionSlot<S>
        val desiredAudioEnabled: Boolean?
        val capGeneration: Int

        synchronized(hubLock) {
            slot = slots[hostId] ?: return null
            capGeneration = slot.connectGeneration
            if (hostOs.isNotBlank()) {
                slot.spec = slot.spec.copy(hostOs = hostOs.trim().lowercase())
                slot.remoteDisplayGeometry.onHostOsUpdated(
                    hostOs = slot.spec.hostOs,
                    supportsDisplayGeometryV2 = slot.supportsDisplayGeometryV2
                )
            }
            slot.hostAudioSupported = audioSupported
            if (p2pEndpointId.isNotBlank()) {
                slot.hostP2pEndpointId = p2pEndpointId
                slot.spec = slot.spec.copy(p2pEndpointId = p2pEndpointId)
            }
            slot.hostFileTransferSupported = fileTransferSupported
            val isActiveSlot = hostId == activeHostId
            desiredAudioEnabled = if (audioSupported && slot.helloAcked) {
                if (isActiveSlot && !activityInBackground) slot.audioEnabled else false
            } else {
                null
            }
        }

        if (desiredAudioEnabled != null && slot.transport.sendAudioControl(desiredAudioEnabled)) {
            reconcileActiveAudioStateAfterSend(
                slot = slot,
                targetGen = capGeneration,
                sentEnabled = desiredAudioEnabled
            )
        }
        return slot
    }

    /**
     * Handles `ControlMessage::HostDisplaysUpdate` (which also advertises v0.6 capability).
     *
     * - On initial connect (strictly after `HelloAck`), automatically sends
     *   `DisplayTargetControl(preferred)` ONLY when the host's saved `preferredDisplayTarget`
     *   is an explicit physical display (`"primary"` / `"physical:..."`) that differs from
     *   [HostDisplaysUpdatePayload.activeDisplayId] AND exists in [HostDisplaysUpdatePayload.displays].
     *   NEVER auto-bounces back to `"virtual"` right after `Hello`: both macOS and Windows hosts
     *   already request virtual display creation on `Hello`, so an initial `activeDisplayId != "virtual"`
     *   means the host already fell back (e.g. Windows VDD attach failure or lock screen) and
     *   auto-sending `DisplayTargetControl("virtual")` would kill the fallback stream and repeat
     *   the exact same failure storm.
     * - If the slot is currently in Warm Standby (`helloAcked == true`) and was not yet paused,
     *   immediately sends `VideoStreamControl(paused = true)`.
     */
    fun onHostDisplaysUpdate(
        hostId: String,
        payload: HostDisplaysUpdatePayload
    ): DisplaysUpdateResult? {
        val slot: HostSessionSlot<S>
        val targetToAutoSwitch: String?
        val shouldPauseStandby: Boolean
        val shouldPauseActiveForBackground: Boolean
        val isActiveSlot: Boolean
        val updateGeneration: Int

        synchronized(hubLock) {
            slot = slots[hostId] ?: return null
            updateGeneration = slot.connectGeneration
            slot.supportsV06Controls = true
            slot.displays = payload.displays
            slot.activeDisplayId = payload.activeDisplayId
            slot.virtualDisplaySupported = payload.virtualSupported
            slot.remoteDisplayGeometry.onHostDisplaysUpdate(
                payload = payload,
                cachedGeometryV2 = slot.displayGeometryV2,
                hostOs = slot.spec.hostOs,
                supportsDisplayGeometryV2 = slot.supportsDisplayGeometryV2
            )

            targetToAutoSwitch = if (slot.helloAcked && !slot.preferredDisplayTargetApplied) {
                slot.preferredDisplayTargetApplied = true
                val preferred = slot.spec.effectivePreferredDisplayTarget
                val targetAvailable = payload.displays.any { it.id == preferred }
                val isExplicitPhysicalPreference = preferred != "virtual"
                if (isExplicitPhysicalPreference && preferred != payload.activeDisplayId && targetAvailable) {
                    preferred
                } else {
                    null
                }
            } else {
                null
            }

            isActiveSlot = (hostId == activeHostId)
            shouldPauseStandby = slot.helloAcked &&
                !isActiveSlot &&
                slot.status == HostSlotStatus.WARM_STANDBY &&
                !slot.videoPausedByStandby
            shouldPauseActiveForBackground = slot.helloAcked &&
                isActiveSlot &&
                activityInBackground &&
                !slot.videoPausedByBackground &&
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
        if (shouldPauseActiveForBackground && slot.transport.sendVideoStreamControl(paused = true)) {
            reconcileActiveVideoPauseStateAfterSend(
                slot = slot,
                targetGen = updateGeneration,
                sentPaused = true
            )
        }

        return DisplaysUpdateResult(
            isActiveSlot = isActiveSlot,
            autoSwitchedTarget = autoSwitched,
            pausedForStandby = pausedForStandby
        )
    }

    /**
     * Records an authoritative `ControlMessage::DisplayGeometryV2` snapshot on [hostId] and updates
     * its derived physical + DPI logical pointer dimensions independently of ABR video scaling.
     */
    fun onDisplayGeometryV2(
        hostId: String,
        payload: DisplayGeometryV2Payload
    ): Boolean {
        synchronized(hubLock) {
            val slot = slots[hostId] ?: return false
            slot.supportsDisplayGeometryV2 = true
            slot.displayGeometryV2 = payload
            val updated = slot.remoteDisplayGeometry.onDisplayGeometryV2(payload, slot.activeDisplayId)
            if (updated && slot.activeDisplayId.isBlank() && slot.remoteDisplayGeometry.activeDisplayId.isNotBlank()) {
                slot.activeDisplayId = slot.remoteDisplayGeometry.activeDisplayId
            }
            return updated
        }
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
        currentSurface: S? = null,
        targetDisplayId: String? = null,
        desiredVirtualSpec: VirtualDisplayOrientationSpec? = null,
        orientationLocked: Boolean = false
    ): HostSwitchResult<S>? {
        val cleanTargetDisplay = targetDisplayId?.trim()?.takeIf { it.isNotEmpty() }
        val target: HostSessionSlot<S>
        val previousId: String?
        val previous: HostSessionSlot<S>?
        val targetConnected: Boolean
        val targetCanAttachSurface: Boolean
        val targetSupportsV06: Boolean
        val targetWasPaused: Boolean
        val targetActiveDisplayId: String
        val targetAudioSupported: Boolean
        val targetAudioEnabled: Boolean
        val targetGeneration: Int
        var sameHost = false
        var sameHostShouldSwitchDisplay = false
        var sameHostAttached = false

        synchronized(hubLock) {
            target = slots[targetHostId] ?: return null
            targetGeneration = target.connectGeneration
            previousId = activeHostId
            if (previousId == targetHostId) {
                sameHost = true
                sameHostAttached = target.surfaceAttached
                sameHostShouldSwitchDisplay = cleanTargetDisplay != null &&
                    target.supportsV06Controls &&
                    target.isConnected &&
                    cleanTargetDisplay != target.activeDisplayId
                previous = null
                targetConnected = false
                targetCanAttachSurface = false
                targetSupportsV06 = false
                targetWasPaused = false
                targetActiveDisplayId = ""
                targetAudioSupported = false
                targetAudioEnabled = false
            } else {
                previous = previousId?.let { slots[it] }
                activeHostId = targetHostId
                targetConnected = target.isConnected
                targetCanAttachSurface = target.canAttachSurface
                targetSupportsV06 = target.supportsV06Controls
                targetWasPaused = target.videoPausedByStandby || target.videoPausedByBackground
                targetActiveDisplayId = target.activeDisplayId
                if (targetConnected) {
                    target.status = HostSlotStatus.ACTIVE
                    if (activityInBackground) {
                        if (targetWasPaused && targetSupportsV06) {
                            target.videoPausedByStandby = false
                            target.videoPausedByBackground = true
                        }
                    } else if (targetWasPaused) {
                        // Paused standby/background slots (especially past 30s grace) may cold-restart
                        // capture/encoder and take >1200ms to emit their first IDR; clear hasFirstFrame
                        // so launch continuity covers SurfaceView seamlessly until a real frame lands.
                        // Keep `videoPausedByStandby`/`videoPausedByBackground` armed until
                        // `sendVideoStreamControl(paused = false)` is confirmed to return `true`.
                        target.hasFirstFrame = false
                    }
                } else if (cleanTargetDisplay != null) {
                    target.spec = target.spec.copy(preferredDisplayTarget = cleanTargetDisplay)
                    target.preferredDisplayTargetApplied = false
                }
                targetAudioSupported = target.hostAudioSupported
                targetAudioEnabled = target.audioEnabled
            }
        }

        if (sameHost) {
            var switchedDisplayTarget: String? = null
            if (sameHostShouldSwitchDisplay &&
                cleanTargetDisplay != null &&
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
                attachedNdkSurface = sameHostAttached,
                resumedFromPausedStandby = false,
                switchedDisplayTarget = switchedDisplayTarget
            )
        }

        if (previous != null) {
            demoteSlotToStandby(previous)
        }

        var attached = false
        var switchedDisplayTarget: String? = null
        var resumedFromStandby = false
        if (targetConnected) {
            if (!activityInBackground && currentSurface != null && isSurfaceValid(currentSurface)) {
                val rawAttached = target.transport.attachVideoSurface(currentSurface)
                var rollbackStaleAttach = false
                attached = synchronized(hubLock) {
                    if (rawAttached &&
                        target.connectGeneration == targetGeneration &&
                        activeHostId == targetHostId &&
                        target.canAttachSurface &&
                        !activityInBackground
                    ) {
                        target.surfaceAttachedGeneration = targetGeneration
                        true
                    } else {
                        if (rawAttached) rollbackStaleAttach = true
                        if (target.surfaceAttachedGeneration == targetGeneration) {
                            target.surfaceAttachedGeneration = null
                        }
                        false
                    }
                }
                if (rollbackStaleAttach) {
                    target.transport.detachVideoSurface()
                }
            }
            if (cleanTargetDisplay != null &&
                targetSupportsV06 &&
                cleanTargetDisplay != targetActiveDisplayId
            ) {
                if (cleanTargetDisplay == "virtual" && desiredVirtualSpec != null && !orientationLocked) {
                    syncVirtualOrientationIfNeeded(
                        hostId = targetHostId,
                        desiredSpec = desiredVirtualSpec,
                        targetDisplayId = "virtual",
                        orientationLocked = false
                    )
                }
                synchronized(hubLock) {
                    target.spec = target.spec.copy(preferredDisplayTarget = cleanTargetDisplay)
                    target.preferredDisplayTargetApplied = true
                }
                if (target.transport.sendDisplayTarget(cleanTargetDisplay)) {
                    synchronized(hubLock) {
                        target.activeDisplayId = cleanTargetDisplay
                    }
                    switchedDisplayTarget = cleanTargetDisplay
                }
            }
            if (!activityInBackground && targetSupportsV06 && targetWasPaused) {
                if (target.transport.sendVideoStreamControl(paused = false)) {
                    resumedFromStandby = reconcileActiveVideoPauseStateAfterSend(
                        slot = target,
                        targetGen = targetGeneration,
                        sentPaused = false,
                        clearFirstFrameOnResume = false
                    )
                }
            }
            if (activityInBackground && targetSupportsV06 && !targetWasPaused) {
                if (target.transport.sendVideoStreamControl(paused = true)) {
                    reconcileActiveVideoPauseStateAfterSend(
                        slot = target,
                        targetGen = targetGeneration,
                        sentPaused = true
                    )
                }
            } else if (!activityInBackground) {
                if (!targetSupportsV06) {
                    target.transport.requestKeyframe()
                } else if (!targetWasPaused && switchedDisplayTarget == null) {
                    target.transport.requestKeyframe()
                }
            }
            if (targetAudioSupported) {
                val desiredAudio = if (activityInBackground) false else targetAudioEnabled
                if (target.transport.sendAudioControl(desiredAudio)) {
                    reconcileActiveAudioStateAfterSend(
                        slot = target,
                        targetGen = targetGeneration,
                        sentEnabled = desiredAudio
                    )
                }
            }
        } else {
            if (!activityInBackground && targetCanAttachSurface && currentSurface != null && isSurfaceValid(currentSurface)) {
                // Transport is up and handshaking: pre-attach surface so frame #0 IDR is never
                // dropped, while sending zero control packets before `HelloAck`.
                val rawAttached = target.transport.attachVideoSurface(currentSurface)
                var rollbackStaleAttach = false
                attached = synchronized(hubLock) {
                    if (rawAttached &&
                        target.connectGeneration == targetGeneration &&
                        activeHostId == targetHostId &&
                        target.canAttachSurface &&
                        !activityInBackground
                    ) {
                        target.surfaceAttachedGeneration = targetGeneration
                        true
                    } else {
                        if (rawAttached) rollbackStaleAttach = true
                        if (target.surfaceAttachedGeneration == targetGeneration) {
                            target.surfaceAttachedGeneration = null
                        }
                        false
                    }
                }
                if (rollbackStaleAttach) {
                    target.transport.detachVideoSurface()
                }
            }
        }

        return HostSwitchResult(
            switched = true,
            previousHostId = previousId,
            activeHostId = targetHostId,
            activeSlot = target,
            attachedNdkSurface = attached,
            resumedFromPausedStandby = resumedFromStandby,
            switchedDisplayTarget = switchedDisplayTarget
        )
    }

    /**
     * Attaches [surface] ONLY to the active slot if its transport is connected
     * (either `HANDSHAKING` for frame #0 pre-attach or `ACTIVE`), binding the lease strictly to
     * the slot's current `connectGeneration`.
     */
    fun attachSurfaceToActive(surface: S): Boolean {
        val slot: HostSessionSlot<S>
        val attachGeneration: Int
        val attachHostId: String
        synchronized(hubLock) {
            if (activityInBackground) return false
            val s = activeHostId?.let { slots[it] } ?: return false
            if (!s.canAttachSurface || !isSurfaceValid(surface)) return false
            slot = s
            attachGeneration = s.connectGeneration
            attachHostId = s.hostId
        }
        val rawAttached = slot.transport.attachVideoSurface(surface)
        var rollbackStaleAttach = false
        val attached = synchronized(hubLock) {
            if (rawAttached &&
                !activityInBackground &&
                slot.connectGeneration == attachGeneration &&
                activeHostId == attachHostId &&
                slot.canAttachSurface
            ) {
                slot.surfaceAttachedGeneration = attachGeneration
                true
            } else {
                if (rawAttached) rollbackStaleAttach = true
                if (slot.surfaceAttachedGeneration == attachGeneration) {
                    slot.surfaceAttachedGeneration = null
                }
                false
            }
        }
        if (rollbackStaleAttach) {
            slot.transport.detachVideoSurface()
        }
        return attached
    }

    /**
     * Detaches any attached surface from [hostId] (including a superseded generation lease).
     */
    fun detachSurfaceForSlot(hostId: String): Boolean {
        val slot: HostSessionSlot<S>
        val hadSurface: Boolean
        synchronized(hubLock) {
            slot = slots[hostId] ?: return false
            hadSurface = slot.hasAnySurfaceAttached
            slot.surfaceAttachedGeneration = null
        }
        if (hadSurface) {
            slot.transport.detachVideoSurface()
        }
        return hadSurface
    }

    /**
     * Detaches the surface from whichever slot currently holds it (enforcing zero stray holders).
     */
    fun detachAllSurfaces() {
        val toDetach = synchronized(hubLock) {
            slots.values.filter { it.hasAnySurfaceAttached }.also { list ->
                for (s in list) {
                    s.surfaceAttachedGeneration = null
                }
            }
        }
        for (slot in toDetach) {
            slot.transport.detachVideoSurface()
        }
    }

    /**
     * Records a transport disconnect on [hostId]. Detaches surface if held, clears `connectedAddr`
     * and `remoteLocked`, and resets all per-connection negotiated capabilities (`supportsV06Controls`,
     * `helloAcked`, `videoPausedByStandby`, etc.) while preserving persistent user host preferences
     * (`spec`, `audioEnabled`, `hasConnectedOnce`).
     */
    fun onSlotDisconnected(
        hostId: String,
        authRejected: Boolean = false,
        statusText: String = "连接已断开",
        connectGeneration: Int? = null
    ): HostSessionSlot<S>? {
        val slot: HostSessionSlot<S>
        val hadSurface: Boolean

        synchronized(hubLock) {
            slot = slots[hostId] ?: return null
            if (connectGeneration != null && connectGeneration != slot.connectGeneration) {
                return null
            }
            slot.isTransportConnected = false
            slot.helloAcked = false
            slot.hasFirstFrame = false
            slot.remoteLocked = false
            slot.supportsV06Controls = false
            slot.supportsDisplayGeometryV2 = false
            slot.connectedAddr = ""
            slot.displays = emptyList()
            slot.displayGeometryV2 = null
            slot.remoteDisplayGeometry.reset()
            slot.activeDisplayId = ""
            slot.videoPausedByStandby = false
            slot.videoPausedByBackground = false
            slot.audioMutedByBackground = false
            slot.hostAudioSupported = false
            slot.hostFileTransferSupported = false
            slot.preferredDisplayTargetApplied = false
            slot.pendingConnectedLabel = ""
            slot.negotiatedColorPrimaries = null
            slot.negotiatedColorTransfer = null
            slot.lastSyncedVirtualSpec = null
            slot.lastDisplayThumbnailRequestMs = -1L
            slot.lastPongAtMs = 0L
            slot.lastInboundTrafficAtMs = 0L
            hadSurface = slot.hasAnySurfaceAttached
            slot.surfaceAttachedGeneration = null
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
            hadSurface = closing.hasAnySurfaceAttached
            closing.surfaceAttachedGeneration = null
            wasConnected = closing.isConnected
            wasActive = (activeHostId == hostId)
            if (wasActive) {
                activeHostId = null
                existingActive = null
                fallback = slots.values.firstOrNull { it.status == HostSlotStatus.WARM_STANDBY }
                    ?: slots.values.firstOrNull { it.isConnected }
                    ?: slots.values.firstOrNull { it.status == HostSlotStatus.HANDSHAKING }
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
                val hadSurface = slot.hasAnySurfaceAttached
                slot.surfaceAttachedGeneration = null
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
        val hadSurface: Boolean
        val wasConnected: Boolean
        val shouldPauseVideo: Boolean
        val shouldMuteAudio: Boolean

        synchronized(hubLock) {
            hadSurface = slot.hasAnySurfaceAttached
            slot.surfaceAttachedGeneration = null
            wasConnected = slot.isConnected
            slot.clearUnlockHandoff()
            if (wasConnected) {
                slot.status = HostSlotStatus.WARM_STANDBY
                val alreadyPausedByBg = slot.videoPausedByBackground
                slot.videoPausedByBackground = false
                shouldPauseVideo = slot.supportsV06Controls && !alreadyPausedByBg
                if (slot.supportsV06Controls && alreadyPausedByBg) {
                    slot.videoPausedByStandby = true
                }
                val alreadyMutedByBg = slot.audioMutedByBackground
                slot.audioMutedByBackground = false
                shouldMuteAudio = slot.hostAudioSupported && !alreadyMutedByBg
            } else {
                slot.videoPausedByBackground = false
                slot.audioMutedByBackground = false
                shouldPauseVideo = false
                shouldMuteAudio = false
            }
        }

        if (hadSurface) {
            slot.transport.detachVideoSurface()
        }
        if (shouldPauseVideo) {
            if (slot.transport.sendVideoStreamControl(paused = true)) {
                synchronized(hubLock) {
                    if (slot.hostId != activeHostId && slot.status == HostSlotStatus.WARM_STANDBY) {
                        slot.videoPausedByStandby = true
                    }
                }
            }
        }
        if (shouldMuteAudio) {
            slot.transport.sendAudioControl(false)
        }
    }
}
