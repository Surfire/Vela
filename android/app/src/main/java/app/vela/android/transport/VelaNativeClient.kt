package app.vela.android.transport

import android.content.Context
import android.view.Surface
import app.vela.android.input.GAMEPAD_MAX_SLOTS
import app.vela.android.input.GamepadSnapshot
import app.vela.android.input.GamepadTargetKind
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.locks.ReentrantReadWriteLock

interface VelaNativeCallback {
    fun onConnected(remoteAddr: String, fingerprintHex: String)
    fun onDisconnected(reason: String)
    fun onError(error: String)
    fun onControlJson(json: String)
    fun onVideoFrame(
        gopId: Int,
        frameId: Int,
        ptsUs: Long,
        width: Int,
        height: Int,
        codec: Int,
        flags: Int,
        payload: ByteArray
    )
    fun onStillFrame(
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        format: Int,
        payload: ByteArray
    )
    fun onAudioFrame(
        seq: Int,
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        codec: Int,
        payload: ByteArray
    ) {}
    fun onFileReceived(
        transferId: Long,
        path: String,
        sizeBytes: Long,
        sha256Hex: String
    ) {}
    fun onCursorUpdate(
        visible: Boolean,
        inBounds: Boolean,
        hotX: Int,
        hotY: Int,
        width: Int,
        height: Int,
        xNorm: Float,
        yNorm: Float,
        shapeHash: Long,
        inputEchoSeq: Int,
        pngBytes: ByteArray?
    ) {}
    /** Additive Wave 1 NDK Zero-GC first-frame notification. */
    fun onNdkFirstFrame(width: Int, height: Int) {}
    /** Additive Wave 1 NDK Zero-GC decoded video frame telemetry for StillFrameGuard & live FPS. */
    fun onNdkVideoStats(fps: Int, gopId: Int, frameId: Int, width: Int, height: Int) {}
    /** Additive Wave 1 NDK Zero-GC per-frame/periodic metadata update. */
    fun onNdkVideoFrameMeta(gopId: Int, frameId: Int, width: Int, height: Int) {}
    /** Additive Wave 1B offloaded low-priority `BinaryAsset (0x07)` frame (icons, thumbnails, clipboard image). */
    fun onBinaryAsset(assetKind: Int, assetId: Long, flags: Int, payload: ByteArray) {}
}

/**
 * Internal abstraction over JNI static methods so pure JVM concurrency tests can exercise
 * `VelaNativeClient`'s `ReentrantReadWriteLock` handle lifecycle without loading `libvela_ffi.so`.
 */
internal interface VelaNativeBridge {
    fun connect(
        endpoints: Array<String>,
        pinnedFingerprint: String,
        p2pEndpointId: String,
        p2pEnabled: Boolean,
        customRelayUrl: String,
        callback: VelaNativeCallback
    ): Long

    fun connect(
        endpoints: Array<String>,
        pinnedFingerprint: String,
        p2pEndpointId: String,
        p2pEnabled: Boolean,
        customRelayUrl: String,
        usbTransportMode: UsbTransportMode,
        handoffAddr: String?,
        callback: VelaNativeCallback
    ): Long = connect(
        endpoints = endpoints,
        pinnedFingerprint = pinnedFingerprint,
        p2pEndpointId = p2pEndpointId,
        p2pEnabled = p2pEnabled,
        customRelayUrl = customRelayUrl,
        callback = callback
    )

    fun sendControlJson(handle: Long, jsonBytes: ByteArray): Boolean
    fun sendFile(handle: Long, transferId: Long, filePath: String): Boolean
    fun setDownloadDir(handle: Long, dirPath: String): Boolean
    fun attachVideoSurface(handle: Long, surface: Surface): Boolean
    fun detachVideoSurface(handle: Long)
    fun sendFastInput(
        handle: Long,
        op: Int,
        flags: Int,
        aux: Int,
        f0: Float,
        f1: Float,
        f2: Float,
        f3: Float,
        f4: Float
    ): Boolean

    fun rebindNetwork(handle: Long): Boolean
    fun rebindNetwork(handle: Long, sameInterface: Boolean): Boolean = rebindNetwork(handle)
    fun pollNdkTelemetry(handle: Long): LongArray?
    fun pollNdkTelemetryInto(handle: Long, out: LongArray): Boolean {
        if (out.size < 7) return false
        val arr = pollNdkTelemetry(handle) ?: return false
        if (arr.size < 7) return false
        System.arraycopy(arr, 0, out, 0, minOf(arr.size, out.size))
        return true
    }
    fun getTransportRttMs(handle: Long): Int = 0
    fun setPeerMediaFlags(handle: Long, flags: Int): Boolean = false
    fun setNdkVideoConfig(
        handle: Long,
        targetFps: Int,
        colorRange: Int,
        colorStandard: Int,
        colorTransfer: Int
    ): Boolean = false
    fun setVideoUltraLowLatency(handle: Long, enabled: Boolean): Boolean = false
    fun bindDirectAaudioSink(clientHandle: Long, aaudioHandle: Long): Boolean = false
    fun takeInboundAudioBytes(handle: Long): Long = 0L
    fun getMediaTelemetrySnapshot(handle: Long): LongArray? = null
    fun authorizeFileTransfer(handle: Long, transferId: Long, maxSizeBytes: Long): Boolean = false
    fun getCurrentPathLabel(handle: Long): String? = null
    fun sendClientAudio(
        handle: Long,
        seq: Int,
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        payload: ByteArray
    ): Boolean = false
    fun disconnect(handle: Long)
}

/**
 * JNI bridge to shared Rust `libvela_ffi.so` (QUIC Stream-per-Frame, RFC 9000 1200B floor / PMTUD off,
 * TLS 1.3 SHA-256 pinning, Happy Eyeballs LAN/Tailscale concurrent connect).
 *
 * Handle safety:
 * - Every `native*` invocation holds the shared `handleLock.readLock()` while checking `handle != 0L`.
 * - `disconnect()` increments `closingCount` (preventing Tokio JNI callback re-entry deadlocks),
 *   acquires the exclusive `handleLock.writeLock()` ONLY to capture & zero `handle = 0L` and bump
 *   `disconnectEpoch`, then releases `handleLock.writeLock()` BEFORE calling `bridge.disconnect(h)`
 *   (which blocks in Rust `CallbackBarrier::drain()` waiting for in-flight JNI callbacks).
 */
class VelaNativeClient internal constructor(
    private val bridge: VelaNativeBridge
) {
    constructor() : this(JniNativeBridge)

    internal val handleLock = ReentrantReadWriteLock()
    private val closingCount = AtomicInteger(0)
    private val permanentlyClosed = AtomicBoolean(false)

    @Volatile
    private var handle: Long = 0L

    private var disconnectEpoch: Long = 0L

    /** Negotiated peer `ProtocolExtensionCapabilities.version` (updated on handshake, reset on disconnect). */
    @Volatile
    var peerExtVersion: Int = 0

    private val pendingPointerLock = Any()
    @Volatile
    private var hasPendingPointerMotion: Boolean = false
    private var pendingMoveActive: Boolean = false
    private var pendingMoveX: Float = 0f
    private var pendingMoveY: Float = 0f
    private var pendingMoveSeq: Int = 0
    private var pendingDeltaActive: Boolean = false
    private var pendingDeltaX: Float = 0f
    private var pendingDeltaY: Float = 0f
    private var pendingDeltaFlags: Int = 0
    private var pendingDeltaSeq: Int = 0

    val isPermanentlyClosed: Boolean
        get() = permanentlyClosed.get()

    /**
     * Lock-free signal marking this client permanently closed before asynchronous teardown runs.
     * Any concurrent or subsequent `connectEx` aborts immediately without leaking a live handle.
     */
    fun markPermanentlyClosed() {
        permanentlyClosed.set(true)
    }

    /**
     * Permanently closes this client instance (e.g. on slot close or Activity `onDestroy`).
     * Any concurrent or subsequent `connectEx` call aborts immediately and frees any newly
     * dialed native handle without exposing it or emitting callbacks.
     */
    fun closePermanently() {
        permanentlyClosed.set(true)
        disconnect()
    }

    private inline fun <T> withHandleReadLock(defaultValue: T, block: (Long) -> T): T {
        if (closingCount.get() > 0 || handle == 0L) return defaultValue
        val readLock = handleLock.readLock()
        readLock.lock()
        return try {
            val h = handle
            if (h == 0L || closingCount.get() > 0) defaultValue else block(h)
        } finally {
            readLock.unlock()
        }
    }

    fun connect(endpoints: List<String>, pinnedFingerprint: String, callback: VelaNativeCallback): Boolean {
        return connectEx(
            endpoints = endpoints,
            pinnedFingerprint = pinnedFingerprint,
            p2pEndpointId = "",
            p2pEnabled = false,
            customRelayUrl = "",
            callback = callback
        )
    }

    fun connectEx(
        endpoints: List<String>,
        pinnedFingerprint: String,
        p2pEndpointId: String,
        p2pEnabled: Boolean,
        customRelayUrl: String,
        callback: VelaNativeCallback,
        usbTransportMode: UsbTransportMode = UsbTransportMode.AUTO,
        handoffAddr: String? = null
    ): Boolean {
        if (permanentlyClosed.get()) return false
        disconnect()
        if (permanentlyClosed.get()) return false
        val epochBeforeConnect = handleLock.readLock().let { rl ->
            rl.lock()
            try {
                disconnectEpoch
            } finally {
                rl.unlock()
            }
        }
        val callbackGateLock = Any()
        val callbacksReady = AtomicBoolean(false)
        val callbacksDropped = AtomicBoolean(false)
        var bufferedConnected: Pair<String, String>? = null
        val bufferedEvents = ArrayList<() -> Unit>()

        fun dispatchOrBuffer(action: () -> Unit) {
            if (callbacksDropped.get()) return
            if (callbacksReady.get()) {
                action()
                return
            }
            var runImmediately = false
            synchronized(callbackGateLock) {
                if (callbacksDropped.get()) return
                if (callbacksReady.get()) {
                    runImmediately = true
                } else {
                    bufferedEvents.add(action)
                }
            }
            if (runImmediately) {
                action()
            }
        }

        val wrapped = object : VelaNativeCallback {
            override fun onConnected(remoteAddr: String, fingerprintHex: String) {
                // Buffer until `handle = h` is committed so `sendHello()` inside `onConnected`
                // never races with `handle == 0L`, and `onConnected` is delivered strictly first.
                if (callbacksDropped.get()) return
                if (callbacksReady.get()) {
                    callback.onConnected(remoteAddr, fingerprintHex)
                    return
                }
                var runImmediately = false
                synchronized(callbackGateLock) {
                    if (callbacksDropped.get()) return
                    if (callbacksReady.get()) {
                        runImmediately = true
                    } else {
                        bufferedConnected = remoteAddr to fingerprintHex
                    }
                }
                if (runImmediately) {
                    callback.onConnected(remoteAddr, fingerprintHex)
                }
            }
            override fun onDisconnected(reason: String) =
                dispatchOrBuffer { callback.onDisconnected(reason) }
            override fun onError(error: String) =
                dispatchOrBuffer { callback.onError(error) }
            override fun onControlJson(json: String) =
                dispatchOrBuffer { callback.onControlJson(json) }
            override fun onVideoFrame(
                gopId: Int,
                frameId: Int,
                ptsUs: Long,
                width: Int,
                height: Int,
                codec: Int,
                flags: Int,
                payload: ByteArray
            ) = dispatchOrBuffer {
                callback.onVideoFrame(gopId, frameId, ptsUs, width, height, codec, flags, payload)
            }
            override fun onStillFrame(
                gopId: Int,
                frameId: Int,
                width: Int,
                height: Int,
                format: Int,
                payload: ByteArray
            ) = dispatchOrBuffer {
                callback.onStillFrame(gopId, frameId, width, height, format, payload)
            }
            override fun onAudioFrame(
                seq: Int,
                ptsUs: Long,
                sampleRate: Int,
                channels: Int,
                codec: Int,
                payload: ByteArray
            ) = dispatchOrBuffer {
                callback.onAudioFrame(seq, ptsUs, sampleRate, channels, codec, payload)
            }
            override fun onFileReceived(
                transferId: Long,
                path: String,
                sizeBytes: Long,
                sha256Hex: String
            ) = dispatchOrBuffer {
                callback.onFileReceived(transferId, path, sizeBytes, sha256Hex)
            }
            override fun onCursorUpdate(
                visible: Boolean,
                inBounds: Boolean,
                hotX: Int,
                hotY: Int,
                width: Int,
                height: Int,
                xNorm: Float,
                yNorm: Float,
                shapeHash: Long,
                inputEchoSeq: Int,
                pngBytes: ByteArray?
            ) = dispatchOrBuffer {
                callback.onCursorUpdate(
                    visible,
                    inBounds,
                    hotX,
                    hotY,
                    width,
                    height,
                    xNorm,
                    yNorm,
                    shapeHash,
                    inputEchoSeq,
                    pngBytes
                )
            }
            override fun onNdkFirstFrame(width: Int, height: Int) =
                dispatchOrBuffer { callback.onNdkFirstFrame(width, height) }
            override fun onNdkVideoStats(fps: Int, gopId: Int, frameId: Int, width: Int, height: Int) =
                dispatchOrBuffer { callback.onNdkVideoStats(fps, gopId, frameId, width, height) }
            override fun onNdkVideoFrameMeta(gopId: Int, frameId: Int, width: Int, height: Int) =
                dispatchOrBuffer { callback.onNdkVideoFrameMeta(gopId, frameId, width, height) }
            override fun onBinaryAsset(assetKind: Int, assetId: Long, flags: Int, payload: ByteArray) =
                dispatchOrBuffer { callback.onBinaryAsset(assetKind, assetId, flags, payload) }
        }
        val endpointArray = endpoints.toTypedArray()
        val h = bridge.connect(
            endpoints = endpointArray,
            pinnedFingerprint = pinnedFingerprint,
            p2pEndpointId = p2pEndpointId,
            p2pEnabled = p2pEnabled,
            customRelayUrl = customRelayUrl,
            usbTransportMode = usbTransportMode,
            handoffAddr = handoffAddr,
            callback = wrapped
        )
        if (h == 0L) {
            val shouldDrop = handleLock.readLock().let { rl ->
                rl.lock()
                try {
                    permanentlyClosed.get() || disconnectEpoch != epochBeforeConnect || closingCount.get() > 0
                } finally {
                    rl.unlock()
                }
            }
            val eventsToFlush: List<() -> Unit> = synchronized(callbackGateLock) {
                callbacksDropped.set(true)
                bufferedConnected = null
                val pending = if (shouldDrop) emptyList() else ArrayList(bufferedEvents)
                bufferedEvents.clear()
                pending
            }
            for (ev in eventsToFlush) {
                ev()
            }
            return false
        }

        var staleDisconnectHandle = 0L
        val writeLock = handleLock.writeLock()
        writeLock.lock()
        try {
            if (permanentlyClosed.get() || disconnectEpoch != epochBeforeConnect || closingCount.get() > 0) {
                // `disconnect()` or `closePermanently()` was invoked while `connect()` was in flight.
                staleDisconnectHandle = h
            } else {
                val previous = handle
                handle = h
                staleDisconnectHandle = previous
            }
        } finally {
            writeLock.unlock()
        }

        if (staleDisconnectHandle == h) {
            synchronized(callbackGateLock) {
                callbacksDropped.set(true)
                bufferedConnected = null
                bufferedEvents.clear()
            }
            bridge.disconnect(h)
            return false
        }
        if (staleDisconnectHandle != 0L) {
            bridge.disconnect(staleDisconnectHandle)
        }

        while (true) {
            var nextConnected: Pair<String, String>? = null
            var batch: List<() -> Unit> = emptyList()
            val done = synchronized(callbackGateLock) {
                if (callbacksDropped.get()) {
                    bufferedConnected = null
                    bufferedEvents.clear()
                    return false
                }
                val c = bufferedConnected
                if (c != null) {
                    bufferedConnected = null
                    nextConnected = c
                    false
                } else if (bufferedEvents.isEmpty()) {
                    callbacksReady.set(true)
                    true
                } else {
                    batch = ArrayList(bufferedEvents)
                    bufferedEvents.clear()
                    false
                }
            }
            if (done) return true
            val conn = nextConnected
            if (conn != null) {
                callback.onConnected(conn.first, conn.second)
                continue
            }
            for (ev in batch) {
                ev()
            }
        }
    }

    fun sendFile(transferId: Long, filePath: String): Boolean {
        if (filePath.isBlank()) return false
        return withHandleReadLock(false) { h -> bridge.sendFile(h, transferId, filePath) }
    }

    fun setDownloadDir(dirPath: String): Boolean {
        if (dirPath.isBlank()) return false
        return withHandleReadLock(false) { h -> bridge.setDownloadDir(h, dirPath) }
    }

    fun attachVideoSurface(surface: Surface): Boolean {
        if (!surface.isValid) return false
        return withHandleReadLock(false) { h -> bridge.attachVideoSurface(h, surface) }
    }

    fun detachVideoSurface() {
        withHandleReadLock(Unit) { h -> bridge.detachVideoSurface(h) }
    }

    fun rebindNetwork(sameInterface: Boolean = false): Boolean =
        withHandleReadLock(false) { h -> bridge.rebindNetwork(h, sameInterface) }

    /**
     * NDK output poll returning `[decodedFrames, gopId, frameId, firstFrameRendered, width, height, fallbackTriggered, gopStartNs]`
     * when supported by `libvela_ffi.so`, or `null` otherwise.
     */
    fun pollNdkTelemetry(): LongArray? =
        withHandleReadLock(null) { h -> bridge.pollNdkTelemetry(h) }

    /**
     * Zero-allocation NDK telemetry poll writing the 7-element snapshot into caller-owned [out].
     */
    fun pollNdkTelemetryInto(out: LongArray): Boolean {
        if (out.size < 7) return false
        return withHandleReadLock(false) { h -> bridge.pollNdkTelemetryInto(h, out) }
    }

    /**
     * Returns the live QUIC transport smoothed RTT in milliseconds (`VelaSession::live_rtt_ms()`),
     * or `0` if disconnected or unavailable on an older `libvela_ffi.so`.
     */
    fun getTransportRttMs(): Int =
        withHandleReadLock(0) { h -> bridge.getTransportRttMs(h) }

    /**
     * Propagates negotiated peer `MediaCapabilitiesV2.media_flags` bitmask down into Rust
     * `VelaSession::set_peer_media_flags` to unlock `0x19/0x1A` Audio RED and `0x1B/0x1C` InputBundle.
     */
    fun setPeerMediaFlags(flags: Int): Boolean =
        withHandleReadLock(false) { h -> bridge.setPeerMediaFlags(h, flags) }

    /**
     * Attaches [player]'s native AAudio pipeline directly onto this live Rust QUIC client handle
     * under `handleLock.readLock()` so 1.0x desktop audio runs 100% inside Rust (`QUIC -> rusty-opus
     * -> single adaptive SPSC ring -> AAudio`, zero JNI hops / zero MediaCodec IPC).
     */
    fun attachDirectAudioTo(
        player: app.vela.android.audio.VelaAudioPlayer,
        sampleRate: Int = app.vela.android.audio.VelaAudioPlayer.DEFAULT_SAMPLE_RATE,
        channels: Int = app.vela.android.audio.VelaAudioPlayer.DEFAULT_CHANNELS
    ): Boolean = withHandleReadLock(false) { h ->
        player.attachDirectNativeClient(h, sampleRate, channels)
    }

    /**
     * Configures the NDK Zero-GC `AMediaCodec` target FPS and color space hints when supported
     * by `libvela_ffi.so`.
     */
    fun setNdkVideoConfig(
        targetFps: Int,
        colorRange: Int = 0,
        colorStandard: Int = 0,
        colorTransfer: Int = 0
    ): Boolean = withHandleReadLock(false) { h ->
        bridge.setNdkVideoConfig(h, targetFps, colorRange, colorStandard, colorTransfer)
    }

    /**
     * Enables or disables NDK ultra-low-latency video playout (0ms immediate `releaseOutputBuffer`
     * and tighter feeder queue) in `libvela_ffi.so`.
     */
    fun setVideoUltraLowLatency(enabled: Boolean): Boolean = withHandleReadLock(false) { h ->
        bridge.setVideoUltraLowLatency(h, enabled)
    }

    /**
     * Binds (or unbinds when `aaudioHandle <= 0L`) a native AAudio sink handle directly to the
     * Rust media receive loop for zero-JNI Opus -> SPSC audio playout.
     */
    fun bindDirectAaudioSink(aaudioHandle: Long): Boolean = withHandleReadLock(false) { h ->
        bridge.bindDirectAaudioSink(h, aaudioHandle)
    }

    /**
     * Atomically takes and resets inbound audio bytes handled directly by the bound Rust AAudio sink.
     */
    fun takeInboundAudioBytes(): Long = withHandleReadLock(0L) { h ->
        bridge.takeInboundAudioBytes(h)
    }

    /**
     * Returns the 12-element client media telemetry snapshot matching `ControlMessage::ClientMediaTelemetry`.
     */
    fun getMediaTelemetrySnapshot(): LongArray? = withHandleReadLock(null) { h ->
        bridge.getMediaTelemetrySnapshot(h)
    }

    /**
     * Sends `ControlMessage::ClientMediaTelemetry` (discriminant 66, gated on `peerExtVersion >= 3`)
     * built from the 12-element native snapshot.
     */
    fun sendClientMediaTelemetry(snapshot: LongArray): Boolean {
        if (peerExtVersion < PROTOCOL_EXTENSION_VERSION_V3) return false
        val json = buildClientMediaTelemetryJson(snapshot) ?: return false
        return sendControlJson(json)
    }

    /**
     * Pre-authorizes an incoming file transfer in Rust `FileTransferAuthorizer` before disk writes.
     */
    fun authorizeFileTransfer(transferId: Long, maxSizeBytes: Long): Boolean =
        withHandleReadLock(false) { h -> bridge.authorizeFileTransfer(h, transferId, maxSizeBytes) }

    /**
     * Queries the live active transport path label (e.g. direct vs relay after iroh upgrade).
     */
    fun getCurrentPathLabel(): String? =
        withHandleReadLock(null) { h -> bridge.getCurrentPathLabel(h) }

    /**
     * Streams a client-to-host Opus virtual microphone packet over QUIC `UniStreamKind::ClientAudioFrame (0x08)`.
     */
    fun sendClientAudio(
        seq: Int,
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        payload: ByteArray
    ): Boolean {
        if (payload.isEmpty() || sampleRate <= 0 || channels !in 1..8) return false
        return withHandleReadLock(false) { h ->
            bridge.sendClientAudio(h, seq, ptsUs.coerceAtLeast(0L), sampleRate, channels, payload)
        }
    }

    fun sendFastInput(
        op: Int,
        flags: Int,
        aux: Int,
        f0: Float,
        f1: Float,
        f2: Float,
        f3: Float,
        f4: Float
    ): Boolean = withHandleReadLock(false) { h ->
        bridge.sendFastInput(h, op, flags, aux, f0, f1, f2, f3, f4)
    }

    fun sendFastPointerMove(xNorm: Float, yNorm: Float, inputSeq: Int = 0) {
        if (!xNorm.isFinite() || !yNorm.isFinite()) return
        val seq = inputSeq and 0xFFFF
        if (!hasPendingPointerMotion) {
            if (sendFastInput(FAST_INPUT_OP_POINTER_MOVE, 0, seq, xNorm, yNorm, 0f, 0f, 0f)) {
                return
            }
        }
        if (closingCount.get() > 0 || handle == 0L) return
        synchronized(pendingPointerLock) {
            if (pendingDeltaActive) {
                if (sendFastInput(
                        FAST_INPUT_OP_POINTER_DELTA,
                        pendingDeltaFlags,
                        pendingDeltaSeq,
                        pendingDeltaX,
                        pendingDeltaY,
                        0f,
                        0f,
                        0f
                    )
                ) {
                    pendingDeltaActive = false
                    pendingDeltaX = 0f
                    pendingDeltaY = 0f
                    pendingDeltaFlags = 0
                    pendingDeltaSeq = 0
                }
            }
            val mergedSeq = if (seq != 0) seq else if (pendingMoveActive) pendingMoveSeq else 0
            if (!pendingDeltaActive &&
                sendFastInput(FAST_INPUT_OP_POINTER_MOVE, 0, mergedSeq, xNorm, yNorm, 0f, 0f, 0f)
            ) {
                pendingMoveActive = false
                pendingMoveSeq = 0
                hasPendingPointerMotion = false
            } else {
                // Never fall back to Stream-0 JSON (which reorders newer moves ahead of older
                // fast-input packets and drops `inputSeq`); replace pending move in place.
                pendingMoveActive = true
                pendingMoveX = xNorm
                pendingMoveY = yNorm
                pendingMoveSeq = mergedSeq
                hasPendingPointerMotion = true
            }
        }
    }

    fun sendFastPointerDelta(
        dx: Float,
        dy: Float,
        inputSeq: Int = 0,
        rawRelative: Boolean = false
    ) {
        if (!dx.isFinite() || !dy.isFinite() || (dx == 0f && dy == 0f)) return
        val flags = if (rawRelative) POINTER_DELTA_FLAG_RAW_RELATIVE else 0
        val seq = inputSeq and 0xFFFF
        // Rust `FastInputSender::enqueue` is the single source of truth for cumulative `(f2, f3)`
        // stamping and `> 32768f` reliable `0x05` resets; Kotlin passes caller `inputSeq` untouched
        // so `CursorUpdateHeader.input_echo_seq` stays synchronized with local cursor prediction.
        if (!hasPendingPointerMotion) {
            if (sendFastInput(FAST_INPUT_OP_POINTER_DELTA, flags, seq, dx, dy, 0f, 0f, 0f)) {
                return
            }
        }
        if (closingCount.get() > 0 || handle == 0L) return
        synchronized(pendingPointerLock) {
            if (pendingMoveActive) {
                if (sendFastInput(
                        FAST_INPUT_OP_POINTER_MOVE,
                        0,
                        pendingMoveSeq,
                        pendingMoveX,
                        pendingMoveY,
                        0f,
                        0f,
                        0f
                    )
                ) {
                    pendingMoveActive = false
                    pendingMoveSeq = 0
                }
            }
            if (pendingDeltaActive && pendingDeltaFlags != flags) {
                if (!pendingMoveActive &&
                    sendFastInput(
                        FAST_INPUT_OP_POINTER_DELTA,
                        pendingDeltaFlags,
                        pendingDeltaSeq,
                        pendingDeltaX,
                        pendingDeltaY,
                        0f,
                        0f,
                        0f
                    )
                ) {
                    pendingDeltaActive = false
                    pendingDeltaX = 0f
                    pendingDeltaY = 0f
                    pendingDeltaFlags = 0
                    pendingDeltaSeq = 0
                }
            }
            val canMerge = pendingDeltaActive && pendingDeltaFlags == flags
            val totalDx = if (canMerge) pendingDeltaX + dx else dx
            val totalDy = if (canMerge) pendingDeltaY + dy else dy
            val mergedSeq = if (seq != 0) seq else if (canMerge) pendingDeltaSeq else 0
            if (!pendingMoveActive && (!pendingDeltaActive || canMerge) &&
                sendFastInput(FAST_INPUT_OP_POINTER_DELTA, flags, mergedSeq, totalDx, totalDy, 0f, 0f, 0f)
            ) {
                pendingDeltaActive = false
                pendingDeltaX = 0f
                pendingDeltaY = 0f
                pendingDeltaFlags = 0
                pendingDeltaSeq = 0
                hasPendingPointerMotion = false
            } else {
                // Never fall back to Stream-0 JSON; coalesce pending delta in place.
                pendingDeltaActive = true
                pendingDeltaX = totalDx
                pendingDeltaY = totalDy
                pendingDeltaFlags = flags
                pendingDeltaSeq = mergedSeq
                hasPendingPointerMotion = true
            }
        }
    }

    internal fun flushPendingPointerMotion(): Boolean {
        if (!hasPendingPointerMotion) return true
        if (closingCount.get() > 0 || handle == 0L) {
            clearPendingPointerMotion()
            return false
        }
        synchronized(pendingPointerLock) {
            if (pendingMoveActive) {
                if (!sendFastInput(
                        FAST_INPUT_OP_POINTER_MOVE,
                        0,
                        pendingMoveSeq,
                        pendingMoveX,
                        pendingMoveY,
                        0f,
                        0f,
                        0f
                    )
                ) {
                    return false
                }
                pendingMoveActive = false
                pendingMoveSeq = 0
            }
            if (pendingDeltaActive) {
                if (!sendFastInput(
                        FAST_INPUT_OP_POINTER_DELTA,
                        pendingDeltaFlags,
                        pendingDeltaSeq,
                        pendingDeltaX,
                        pendingDeltaY,
                        0f,
                        0f,
                        0f
                    )
                ) {
                    hasPendingPointerMotion = true
                    return false
                }
                pendingDeltaActive = false
                pendingDeltaX = 0f
                pendingDeltaY = 0f
                pendingDeltaFlags = 0
                pendingDeltaSeq = 0
            }
            hasPendingPointerMotion = false
            return true
        }
    }

    private fun clearPendingPointerMotion() {
        if (!hasPendingPointerMotion) return
        synchronized(pendingPointerLock) {
            pendingMoveActive = false
            pendingMoveX = 0f
            pendingMoveY = 0f
            pendingMoveSeq = 0
            pendingDeltaActive = false
            pendingDeltaX = 0f
            pendingDeltaY = 0f
            pendingDeltaFlags = 0
            pendingDeltaSeq = 0
            hasPendingPointerMotion = false
        }
    }

    fun sendFastScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
        val phaseFlag = when (phase) {
            "Momentum" -> 1
            "Ended" -> 2
            "Began" -> 3
            else -> 0
        }
        if (!sendFastInput(FAST_INPUT_OP_SCROLL, phaseFlag, 0, xNorm, yNorm, dx, dy, 0f)) {
            sendScroll(xNorm, yNorm, dx, dy, phase)
        }
    }

    fun sendFastStylus(
        xNorm: Float,
        yNorm: Float,
        pressure: Float,
        tiltX: Float,
        tiltY: Float,
        flags: Int,
        inputSeq: Int = 0
    ) {
        if (!sendFastInput(FAST_INPUT_OP_STYLUS, flags, inputSeq and 0xFFFF, xNorm, yNorm, pressure, tiltX, tiltY)) {
            sendPointerMove(xNorm, yNorm)
        }
    }

    fun sendFastGamepadState(snapshot: GamepadSnapshot, reliableEdge: Boolean): Boolean {
        val clean = snapshot.sanitized()
        return sendFastInput(
            op = FAST_INPUT_OP_GAMEPAD_STATE,
            flags = clean.fastInputFlags(reliableEdge),
            aux = clean.buttons and 0xFFFF,
            f0 = clean.lx,
            f1 = clean.ly,
            f2 = clean.rx,
            f3 = clean.ry,
            f4 = clean.packTriggers()
        )
    }

    fun sendGamepadConnect(slot: Int, kind: GamepadTargetKind, name: String): Boolean {
        val clampedSlot = slot.coerceIn(0, GAMEPAD_MAX_SLOTS - 1)
        return sendControlJson(
            JSONObject().put(
                "GamepadConnect",
                JSONObject()
                    .put("slot", clampedSlot)
                    .put("kind", kind.wireValue)
                    .put("name", name)
            ).toString()
        )
    }

    fun sendGamepadDisconnect(slot: Int): Boolean {
        val clampedSlot = slot.coerceIn(0, GAMEPAD_MAX_SLOTS - 1)
        return sendControlJson(
            JSONObject().put(
                "GamepadDisconnect",
                JSONObject().put("slot", clampedSlot)
            ).toString()
        )
    }

    fun sendControlJson(json: String): Boolean {
        val bytes = json.toByteArray(Charsets.UTF_8)
        return withHandleReadLock(false) { h -> bridge.sendControlJson(h, bytes) }
    }

    fun disconnect() {
        peerExtVersion = 0
        clearPendingPointerMotion()
        closingCount.incrementAndGet()
        try {
            val hToDisconnect: Long
            val writeLock = handleLock.writeLock()
            writeLock.lock()
            try {
                disconnectEpoch += 1L
                hToDisconnect = handle
                handle = 0L
            } finally {
                writeLock.unlock()
            }
            if (hToDisconnect != 0L) {
                // Invoked strictly OUTSIDE `handleLock.writeLock()` so in-flight JNI callbacks
                // running under Rust `CallbackBarrier::run()` never ABBA-deadlock on `readLock`.
                bridge.disconnect(hToDisconnect)
            }
        } finally {
            closingCount.decrementAndGet()
        }
    }

    fun sendHello(
        clientName: String,
        width: Int,
        height: Int,
        scale: Int,
        portrait: Boolean,
        hevc: Boolean = true,
        pairingToken: String? = null,
        clientId: String? = null
    ): Boolean {
        val body = JSONObject().apply {
            put("protocol_version", 1)
            put("client_name", clientName)
            put("width", width)
            put("height", height)
            put("scale", scale)
            put("orientation", if (portrait) "Portrait" else "Landscape")
            put("prefer_codec", if (hevc) "Hevc" else "H264")
            if (!pairingToken.isNullOrBlank()) {
                put("pairing_token", pairingToken.trim())
            }
            if (!clientId.isNullOrBlank()) {
                put("client_id", clientId.trim())
            }
        }
        return sendControlJson(JSONObject().put("Hello", body).toString())
    }

    fun sendOrientation(portrait: Boolean, width: Int, height: Int, scale: Int): Boolean {
        val body = JSONObject().apply {
            put("orientation", if (portrait) "Portrait" else "Landscape")
            put("width", width)
            put("height", height)
            put("scale", scale)
        }
        return sendControlJson(JSONObject().put("SetOrientation", body).toString())
    }

    fun sendPointerMove(xNorm: Float, yNorm: Float) {
        val ev = JSONObject().put(
            "PointerMove",
            JSONObject().put("x_norm", xNorm.toDouble()).put("y_norm", yNorm.toDouble())
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendPointerDelta(dx: Float, dy: Float) {
        val ev = JSONObject().put(
            "PointerDelta",
            JSONObject().put("dx", dx.toDouble()).put("dy", dy.toDouble())
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendPointerButton(
        xNorm: Float,
        yNorm: Float,
        button: String,
        down: Boolean,
        useCurrentPos: Boolean
    ) {
        if (hasPendingPointerMotion) {
            flushPendingPointerMotion()
        }
        if (peerExtVersion >= PROTOCOL_EXTENSION_VERSION_V3) {
            val buttonCode = when (button) {
                "Left" -> 0
                "Right" -> 1
                "Middle" -> 2
                else -> -1
            }
            if (buttonCode >= 0) {
                val flags = (if (down) FAST_INPUT_FLAG_DOWN else 0) or
                    (if (useCurrentPos) FAST_INPUT_FLAG_USE_CURRENT_POS else 0)
                val safeX = if (xNorm.isFinite()) xNorm else 0f
                val safeY = if (yNorm.isFinite()) yNorm else 0f
                if (sendFastInput(FAST_INPUT_OP_POINTER_BUTTON, flags, buttonCode, safeX, safeY, 0f, 0f, 0f)) {
                    return
                }
            }
        }
        val ev = JSONObject().put(
            "PointerButton",
            JSONObject()
                .put("x_norm", xNorm.toDouble())
                .put("y_norm", yNorm.toDouble())
                .put("button", button)
                .put("down", down)
                .put("use_current_pos", useCurrentPos)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
        val ev = JSONObject().put(
            "Scroll",
            JSONObject()
                .put("x_norm", xNorm.toDouble())
                .put("y_norm", yNorm.toDouble())
                .put("dx", dx.toDouble())
                .put("dy", dy.toDouble())
                .put("phase", phase)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendKey(macKeycode: Int, modifiers: Int, down: Boolean) {
        if (hasPendingPointerMotion) {
            flushPendingPointerMotion()
        }
        if (peerExtVersion >= PROTOCOL_EXTENSION_VERSION_V3) {
            val flags = if (down) FAST_INPUT_FLAG_DOWN else 0
            val aux = macKeycode and 0xFFFF
            val modLo = (modifiers and 0xFFFF).toFloat()
            val modHi = ((modifiers ushr 16) and 0xFFFF).toFloat()
            if (sendFastInput(FAST_INPUT_OP_KEY, flags, aux, modLo, modHi, 0f, 0f, 0f)) {
                return
            }
        }
        val ev = JSONObject().put(
            "Key",
            JSONObject()
                .put("mac_keycode", macKeycode)
                .put("modifiers", modifiers)
                .put("down", down)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendKeyTap(macKeycode: Int, modifiers: Int = 0) {
        sendKey(macKeycode, modifiers, true)
        sendKey(macKeycode, modifiers, false)
    }

    fun sendTextCommit(text: String, bracketedPasteIfMultiline: Boolean = true) {
        if (text.isEmpty()) return
        val ev = JSONObject().put(
            "TextCommit",
            JSONObject()
                .put("text", text)
                .put("bracketed_paste_if_multiline", bracketedPasteIfMultiline)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendSemanticTap(xNorm: Float, yNorm: Float) {
        val ev = JSONObject().put(
            "SemanticTap",
            JSONObject().put("x_norm", xNorm.toDouble()).put("y_norm", yNorm.toDouble())
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendConfirmFocusBorrow(xNorm: Float, yNorm: Float, button: String = "Left") {
        val ev = JSONObject().put(
            "ConfirmFocusBorrow",
            JSONObject()
                .put("x_norm", xNorm.toDouble())
                .put("y_norm", yNorm.toDouble())
                .put("button", button)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun requestWindows() = sendControlJson("\"WindowListRequest\"")

    fun requestWindowThumbnails(maxWidth: Int = 360, maxHeight: Int = 260) =
        sendControlJson(
            JSONObject().put(
                "WindowThumbnailsRequest",
                JSONObject()
                    .put("max_width", maxWidth)
                    .put("max_height", maxHeight)
            ).toString()
        )

    fun pullWindow(windowId: Int) =
        sendControlJson(JSONObject().put("PullWindow", JSONObject().put("window_id", windowId)).toString())

    fun returnWindow(windowId: Int) =
        sendControlJson(JSONObject().put("ReturnWindow", JSONObject().put("window_id", windowId)).toString())

    fun returnAllWindows() = sendControlJson("\"ReturnAllWindows\"")

    fun focusWindow(windowId: Int) =
        sendControlJson(JSONObject().put("FocusWindow", JSONObject().put("window_id", windowId)).toString())

    fun inspectAx(xNorm: Float, yNorm: Float) =
        sendControlJson(
            JSONObject().put(
                "AxInspectRequest",
                JSONObject().put("x_norm", xNorm.toDouble()).put("y_norm", yNorm.toDouble())
            ).toString()
        )

    fun requestKeyframe() = sendControlJson("\"RequestKeyframe\"")

    fun sendSwitchSpace(direction: Int) =
        sendControlJson(
            JSONObject().put(
                "SwitchSpace",
                JSONObject().put("direction", direction)
            ).toString()
        )

    fun sendPinchZoom(scaleDelta: Float, xNorm: Float, yNorm: Float) =
        sendControlJson(
            JSONObject().put(
                "PinchZoom",
                JSONObject()
                    .put("scale_delta", scaleDelta.toDouble())
                    .put("x_norm", xNorm.toDouble())
                    .put("y_norm", yNorm.toDouble())
            ).toString()
        )

    fun sendAudioControl(enabled: Boolean) =
        sendControlJson(
            JSONObject().put(
                "AudioControl",
                JSONObject().put("enabled", enabled)
            ).toString()
        )

    fun sendClipboardPush(text: String) =
        sendControlJson(
            JSONObject().put(
                "ClipboardPush",
                JSONObject().put("text", text)
            ).toString()
        )

    fun sendClipboardImage(mime: String, dataBase64: String, contentHash: String) =
        sendControlJson(
            JSONObject().put(
                "ClipboardImage",
                JSONObject()
                    .put("mime", mime)
                    .put("data_base64", dataBase64)
                    .put("content_hash", contentHash)
            ).toString()
        )

    fun sendFileOffer(transferId: Long, filename: String, sizeBytes: Long, sha256Hex: String) =
        sendControlJson(
            JSONObject().put(
                "FileOffer",
                JSONObject()
                    .put("transfer_id", transferId)
                    .put("filename", filename)
                    .put("size_bytes", sizeBytes)
                    .put("sha256_hex", sha256Hex)
            ).toString()
        )

    fun sendFileResponse(transferId: Long, accepted: Boolean, reason: String = "") =
        sendControlJson(
            JSONObject().put(
                "FileResponse",
                JSONObject()
                    .put("transfer_id", transferId)
                    .put("accepted", accepted)
                    .put("reason", reason)
            ).toString()
        )

    fun sendFileProgress(
        transferId: Long,
        bytesDone: Long,
        totalBytes: Long,
        done: Boolean,
        error: String = ""
    ): Boolean = sendControlJson(
        JSONObject().put(
            "FileProgress",
            JSONObject()
                .put("transfer_id", transferId)
                .put("bytes_done", bytesDone.coerceAtLeast(0L))
                .put("total_bytes", totalBytes.coerceAtLeast(0L))
                .put("done", done)
                .put("error", error)
        ).toString()
    )

    fun sendClientCapabilities(
        maxRefreshHz: Int,
        formFactor: String,
        displayPlacement: String,
        supportsHevc10Bit: Boolean,
        supportsHevc444: Boolean,
        supportsClientCursor: Boolean,
        supportsStylus: Boolean,
        supportsClientMic: Boolean = false,
        colorPrimaries: String? = null,
        colorTransfer: String? = null
    ): Boolean {
        val body = JSONObject().apply {
            put("max_refresh_hz", maxRefreshHz)
            put("form_factor", formFactor)
            put("display_placement", displayPlacement)
            put("supports_hevc_10bit", supportsHevc10Bit)
            put("supports_hevc_444", supportsHevc444)
            put("supports_client_cursor", supportsClientCursor)
            put("supports_stylus", supportsStylus)
            put("supports_client_mic", supportsClientMic)
            if (!colorPrimaries.isNullOrBlank()) {
                put("color_primaries", colorPrimaries.trim())
            }
            if (!colorTransfer.isNullOrBlank()) {
                put("color_transfer", colorTransfer.trim())
            }
        }
        return sendControlJson(JSONObject().put("ClientCapabilities", body).toString())
    }

    fun sendAudioMicControl(micEnabled: Boolean): Boolean =
        sendControlJson(
            JSONObject().put(
                "AudioMicControl",
                JSONObject().put("mic_enabled", micEnabled)
            ).toString()
        )

    fun sendDisplayPlacement(placement: String): Boolean =
        sendControlJson(
            JSONObject().put(
                "DisplayPlacementControl",
                JSONObject().put("placement", placement)
            ).toString()
        )

    fun sendRefreshRate(targetHz: Int): Boolean =
        sendControlJson(
            JSONObject().put(
                "RefreshRateControl",
                JSONObject().put("target_hz", targetHz)
            ).toString()
        )

    fun sendVideoQuality(colorMode: String): Boolean =
        sendControlJson(
            JSONObject().put(
                "VideoQualityControl",
                JSONObject().put("color_mode", colorMode)
            ).toString()
        )

    fun sendDisplayTarget(target: String): Boolean {
        val clean = target.trim()
        if (clean.isEmpty()) return false
        return sendControlJson(
            JSONObject().put(
                "DisplayTargetControl",
                JSONObject().put("target", clean)
            ).toString()
        )
    }

    fun sendVideoStreamControl(paused: Boolean): Boolean =
        sendControlJson(
            JSONObject().put(
                "VideoStreamControl",
                JSONObject().put("paused", paused)
            ).toString()
        )

    fun requestDisplayThumbnails(maxWidth: Int = 960, maxHeight: Int = 960): Boolean =
        sendControlJson(
            JSONObject().put(
                "DisplayThumbnailsRequest",
                JSONObject()
                    .put("max_width", maxWidth.coerceIn(64, 1920))
                    .put("max_height", maxHeight.coerceIn(64, 1080))
            ).toString()
        )

    fun sendPing(tsUs: Long): Boolean =
        sendControlJson(
            JSONObject().put(
                "Ping",
                JSONObject().put("ts_us", tsUs.coerceAtLeast(0L))
            ).toString()
        )

    fun sendLiveSessionControl(
        active: Boolean,
        provider: String? = null,
        ttsModel: String? = null,
        controlMode: String? = null,
        textInput: String? = null,
        bargeIn: Boolean = false,
        confirmToken: String? = null,
        followAgentDisplay: Boolean? = null
    ): Boolean {
        val body = JSONObject().apply {
            put("active", active)
            put("provider", provider?.trim()?.takeIf { it.isNotEmpty() } ?: JSONObject.NULL)
            put("tts_model", ttsModel?.trim()?.takeIf { it.isNotEmpty() } ?: JSONObject.NULL)
            put("control_mode", controlMode?.trim()?.takeIf { it.isNotEmpty() } ?: JSONObject.NULL)
            put("text_input", textInput?.takeIf { it.isNotEmpty() } ?: JSONObject.NULL)
            put("barge_in", bargeIn)
            put("confirm_token", confirmToken?.trim()?.takeIf { it.isNotEmpty() } ?: JSONObject.NULL)
            put("follow_agent_display", followAgentDisplay ?: JSONObject.NULL)
        }
        return sendControlJson(JSONObject().put("LiveSessionControl", body).toString())
    }

    fun sendRtcMediaCapabilities(
        version: Int = 1,
        maxDatagramBytes: Int = 1080,
        fecSchemes: Int = 3,
        adaptiveEnabled: Boolean = true
    ): Boolean {
        val body = JSONObject().apply {
            put("version", version.coerceIn(0, 65535))
            put("max_datagram_bytes", maxDatagramBytes.coerceIn(0, 65535))
            put("fec_schemes", fecSchemes.coerceIn(0, 255))
            put("adaptive_enabled", adaptiveEnabled)
        }
        return sendControlJson(JSONObject().put("RtcMediaCapabilities", body).toString())
    }

    fun sendProtocolExtensionCapabilities(
        version: Int = PROTOCOL_EXTENSION_VERSION_V5,
        supportsDesktopStateV2: Boolean = true,
        supportsDisplayGeometryV2: Boolean = true
    ): Boolean {
        val body = JSONObject().apply {
            put("version", version.coerceIn(0, 65535))
            put("supports_desktop_state_v2", supportsDesktopStateV2)
            put("supports_display_geometry_v2", supportsDisplayGeometryV2)
        }
        return sendControlJson(JSONObject().put("ProtocolExtensionCapabilities", body).toString())
    }

    /**
     * Negotiates v5 (`PROTOCOL_EXTENSION_VERSION_V5 = 5`) media capabilities
     * (`ControlMessage::MediaCapabilitiesV2`, discriminant 67).
     */
    fun sendMediaCapabilitiesV2(
        supportsUnlockedStillOverlay: Boolean? = null,
        colorRange: String? = null,
        mediaFlags: Int? = DEFAULT_MEDIA_FLAGS
    ): Boolean {
        val body = JSONObject().apply {
            if (supportsUnlockedStillOverlay != null) {
                put("supports_unlocked_still_overlay", supportsUnlockedStillOverlay)
            }
            if (!colorRange.isNullOrBlank()) {
                put("color_range", colorRange.trim())
            }
            if (mediaFlags != null && mediaFlags > 0) {
                put("media_flags", mediaFlags)
            }
        }
        return sendControlJson(JSONObject().put("MediaCapabilitiesV2", body).toString())
    }

    /**
     * Submits encrypted remote lock/login credentials over mTLS 1.3 QUIC Stream 0
     * (`ControlMessage::UnlockSessionRequest`, discriminant 64). Never logs `secret`.
     */
    fun sendUnlockSessionRequest(
        requestId: Int,
        username: String,
        secret: String,
        autoSubmit: Boolean = true
    ): Boolean {
        val body = JSONObject().apply {
            put("request_id", requestId.coerceAtLeast(0))
            put("username", username)
            put("secret", secret)
            put("auto_submit", autoSubmit)
        }
        return sendControlJson(JSONObject().put("UnlockSessionRequest", body).toString())
    }

    fun sendDisconnect() = sendControlJson("\"Disconnect\"")

    private object JniNativeBridge : VelaNativeBridge {
        override fun connect(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            callback: VelaNativeCallback
        ): Long = connect(
            endpoints = endpoints,
            pinnedFingerprint = pinnedFingerprint,
            p2pEndpointId = p2pEndpointId,
            p2pEnabled = p2pEnabled,
            customRelayUrl = customRelayUrl,
            usbTransportMode = UsbTransportMode.AUTO,
            handoffAddr = null,
            callback = callback
        )

        override fun connect(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            usbTransportMode: UsbTransportMode,
            handoffAddr: String?,
            callback: VelaNativeCallback
        ): Long {
            ensureNativeLoaded()
            if (handoffAddr != null) {
                try {
                    return nativeConnectForHandoff(
                        endpoints, pinnedFingerprint, p2pEndpointId, p2pEnabled,
                        customRelayUrl, usbTransportMode.jniCode, handoffAddr, callback
                    )
                } catch (_: UnsatisfiedLinkError) {
                    // Older native libraries retain their normal race and USB priority.
                }
            }
            return try {
                nativeConnectWithMode(
                    endpoints,
                    pinnedFingerprint,
                    p2pEndpointId,
                    p2pEnabled,
                    customRelayUrl,
                    usbTransportMode.jniCode,
                    callback
                )
            } catch (_: UnsatisfiedLinkError) {
                try {
                    nativeConnectEx(
                        endpoints,
                        pinnedFingerprint,
                        p2pEndpointId,
                        p2pEnabled,
                        customRelayUrl,
                        callback
                    )
                } catch (_: UnsatisfiedLinkError) {
                    nativeConnect(endpoints, pinnedFingerprint, callback)
                }
            }
        }

        override fun sendControlJson(handle: Long, jsonBytes: ByteArray): Boolean =
            nativeSendControlJson(handle, jsonBytes)

        override fun sendFile(handle: Long, transferId: Long, filePath: String): Boolean = try {
            nativeSendFile(handle, transferId, filePath)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun setDownloadDir(handle: Long, dirPath: String): Boolean = try {
            nativeSetDownloadDir(handle, dirPath)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun attachVideoSurface(handle: Long, surface: Surface): Boolean = try {
            nativeAttachVideoSurface(handle, surface)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun detachVideoSurface(handle: Long) {
            try {
                nativeDetachVideoSurface(handle)
            } catch (_: UnsatisfiedLinkError) {
            }
        }

        override fun sendFastInput(
            handle: Long,
            op: Int,
            flags: Int,
            aux: Int,
            f0: Float,
            f1: Float,
            f2: Float,
            f3: Float,
            f4: Float
        ): Boolean = try {
            nativeSendFastInput(handle, op, flags, aux, f0, f1, f2, f3, f4)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun rebindNetwork(handle: Long): Boolean = try {
            nativeRebindNetwork(handle)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun rebindNetwork(handle: Long, sameInterface: Boolean): Boolean = try {
            nativeRebindNetworkEx(handle, sameInterface)
        } catch (_: UnsatisfiedLinkError) {
            rebindNetwork(handle)
        }

        override fun pollNdkTelemetry(handle: Long): LongArray? = try {
            nativeGetNdkTelemetry(handle)
        } catch (_: UnsatisfiedLinkError) {
            null
        }

        override fun pollNdkTelemetryInto(handle: Long, out: LongArray): Boolean {
            if (out.size < 7) return false
            return try {
                nativePollNdkTelemetryInto(handle, out)
            } catch (_: UnsatisfiedLinkError) {
                val arr = pollNdkTelemetry(handle) ?: return false
                if (arr.size < 7) return false
                System.arraycopy(arr, 0, out, 0, minOf(arr.size, out.size))
                true
            }
        }

        override fun getTransportRttMs(handle: Long): Int = try {
            nativeGetTransportRttMs(handle)
        } catch (_: UnsatisfiedLinkError) {
            0
        }

        override fun setPeerMediaFlags(handle: Long, flags: Int): Boolean = try {
            nativeSetPeerMediaFlags(handle, flags)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun setNdkVideoConfig(
            handle: Long,
            targetFps: Int,
            colorRange: Int,
            colorStandard: Int,
            colorTransfer: Int
        ): Boolean = try {
            nativeSetNdkVideoConfig(handle, targetFps, colorRange, colorStandard, colorTransfer)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun setVideoUltraLowLatency(handle: Long, enabled: Boolean): Boolean = try {
            nativeSetVideoUltraLowLatency(handle, enabled)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun bindDirectAaudioSink(clientHandle: Long, aaudioHandle: Long): Boolean = try {
            nativeBindDirectAaudioSink(clientHandle, aaudioHandle)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun takeInboundAudioBytes(handle: Long): Long = try {
            nativeTakeInboundAudioBytes(handle)
        } catch (_: UnsatisfiedLinkError) {
            0L
        }

        override fun getMediaTelemetrySnapshot(handle: Long): LongArray? = try {
            nativeGetMediaTelemetrySnapshot(handle)
        } catch (_: UnsatisfiedLinkError) {
            null
        }

        override fun authorizeFileTransfer(
            handle: Long,
            transferId: Long,
            maxSizeBytes: Long
        ): Boolean = try {
            nativeAuthorizeFileTransfer(handle, transferId, maxSizeBytes)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun getCurrentPathLabel(handle: Long): String? = try {
            nativeGetCurrentPathLabel(handle)?.takeIf { it.isNotBlank() }
        } catch (_: UnsatisfiedLinkError) {
            null
        }

        override fun sendClientAudio(
            handle: Long,
            seq: Int,
            ptsUs: Long,
            sampleRate: Int,
            channels: Int,
            payload: ByteArray
        ): Boolean = try {
            nativeSendClientAudio(handle, seq, ptsUs, sampleRate, channels, payload)
        } catch (_: UnsatisfiedLinkError) {
            false
        }

        override fun disconnect(handle: Long) {
            nativeDisconnect(handle)
        }
    }

    companion object {
        const val FAST_INPUT_OP_POINTER_MOVE = 1
        const val FAST_INPUT_OP_POINTER_DELTA = 2
        const val FAST_INPUT_OP_SCROLL = 3
        const val FAST_INPUT_OP_STYLUS = 4
        const val FAST_INPUT_OP_GAMEPAD_STATE = 5
        const val FAST_INPUT_OP_POINTER_BUTTON = 6
        const val FAST_INPUT_OP_KEY = 7

        const val FAST_INPUT_FLAG_DOWN = 0x01
        const val FAST_INPUT_FLAG_USE_CURRENT_POS = 0x02

        const val POINTER_DELTA_FLAG_RAW_RELATIVE = 0x01
        const val POINTER_DELTA_FLAG_CUMULATIVE = 0x02

        const val PROTOCOL_EXTENSION_VERSION_V2 = 2
        const val PROTOCOL_EXTENSION_VERSION_V3 = 3
        const val PROTOCOL_EXTENSION_VERSION_V4 = 4
        const val PROTOCOL_EXTENSION_VERSION_V5 = 5
        const val MEDIA_CAP_AUDIO_DATAGRAM_V1 = 1 shl 0
        const val MEDIA_CAP_INPUT_BUNDLE_V1 = 1 shl 1
        const val MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1 = 1 shl 2
        const val DEFAULT_MEDIA_FLAGS =
            MEDIA_CAP_AUDIO_DATAGRAM_V1 or
                MEDIA_CAP_INPUT_BUNDLE_V1 or
                MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1
        const val ASSET_KIND_APP_ICON = 1
        const val ASSET_KIND_WINDOW_THUMBNAIL = 2
        const val ASSET_KIND_CLIPBOARD_IMAGE = 3
        const val BINARY_ASSET_FLAG_DISPLAY_THUMBNAIL = 0x0001
        const val MEDIA_TELEMETRY_SNAPSHOT_LEN = 12

        fun buildClientMediaTelemetryJson(snapshot: LongArray): String? {
            if (snapshot.size < MEDIA_TELEMETRY_SNAPSHOT_LEN) return null
            val body = JSONObject().apply {
                put("ndk_decoder_active", snapshot[0] != 0L)
                put("ultra_low_latency_active", snapshot[1] != 0L)
                put("feeder_queue_depth", snapshot[2].coerceIn(0L, 255L).toInt())
                put("playout_delay_ms_x10", snapshot[3].coerceIn(0L, 65535L).toInt())
                put("decode_time_us_p95", snapshot[4].coerceIn(0L, 65535L).toInt())
                put("rendered_fps", snapshot[5].coerceIn(0L, 255L).toInt())
                put("aaudio_direct_bound", snapshot[6] != 0L)
                put("aaudio_exclusive", snapshot[7] != 0L)
                put("aaudio_ring_ms_x10", snapshot[8].coerceIn(0L, 65535L).toInt())
                put("aaudio_underruns", snapshot[9].coerceIn(0L, 0xFFFF_FFFFL))
                put("pointer_delta_dgram_sent", snapshot[10].coerceIn(0L, 0xFFFF_FFFFL))
                put("pointer_delta_stream_sent", snapshot[11].coerceIn(0L, 0xFFFF_FFFFL))
            }
            return JSONObject().put("ClientMediaTelemetry", body).toString()
        }

        private val nativeLoaded: Boolean by lazy {
            System.loadLibrary("vela_ffi")
            true
        }

        private fun ensureNativeLoaded() {
            check(nativeLoaded)
        }

        fun initAndroidContext(context: Context) {
            try {
                ensureNativeLoaded()
                val appCtx = context.applicationContext
                nativeInitContext(appCtx)
                try {
                    val identityDir = java.io.File(appCtx.filesDir, "identity").apply { mkdirs() }
                    nativeSetIdentityDir(identityDir.absolutePath)
                } catch (_: UnsatisfiedLinkError) {
                } catch (_: Throwable) {
                }
            } catch (_: UnsatisfiedLinkError) {
            }
        }

        fun getClientFingerprint(): String? = try {
            ensureNativeLoaded()
            nativeGetClientFingerprint()?.trim()?.takeIf { it.isNotEmpty() }
        } catch (_: UnsatisfiedLinkError) {
            null
        } catch (_: Throwable) {
            null
        }

        /**
         * Verifies an Ed25519 detached manifest signature via Rust `vela-domain` (`ring`).
         * Returns `true` / `false` when native verification ran, or `null` if the native symbol
         * is unavailable (e.g. pure JVM unit test or legacy `.so`).
         */
        fun verifyManifestEd25519(
            publicKey: ByteArray,
            message: ByteArray,
            signature: ByteArray
        ): Boolean? = try {
            ensureNativeLoaded()
            nativeVerifyManifestEd25519(publicKey, message, signature)
        } catch (_: UnsatisfiedLinkError) {
            null
        } catch (_: Throwable) {
            null
        }

        fun sanitizeFilenameNative(rawName: String): String? = try {
            ensureNativeLoaded()
            nativeSanitizeFilename(rawName)?.takeIf { it.isNotBlank() }
        } catch (_: UnsatisfiedLinkError) {
            null
        } catch (_: Throwable) {
            null
        }

        @JvmStatic
        private external fun nativeInitContext(appContext: Context)

        @JvmStatic
        private external fun nativeSetIdentityDir(dirPath: String)

        @JvmStatic
        private external fun nativeGetClientFingerprint(): String?

        @JvmStatic
        private external fun nativeConnect(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            callback: VelaNativeCallback
        ): Long

        @JvmStatic
        private external fun nativeConnectEx(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            callback: VelaNativeCallback
        ): Long

        @JvmStatic
        private external fun nativeConnectWithMode(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            usbMode: Int,
            callback: VelaNativeCallback
        ): Long

        @JvmStatic
        private external fun nativeConnectForHandoff(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            usbMode: Int,
            handoffAddr: String,
            callback: VelaNativeCallback
        ): Long

        @JvmStatic
        private external fun nativeSendControlJson(handle: Long, jsonBytes: ByteArray): Boolean

        @JvmStatic
        private external fun nativeSendFile(handle: Long, transferId: Long, filePath: String): Boolean

        @JvmStatic
        private external fun nativeSetDownloadDir(handle: Long, dirPath: String): Boolean

        @JvmStatic
        private external fun nativeAttachVideoSurface(handle: Long, surface: Surface): Boolean

        @JvmStatic
        private external fun nativeDetachVideoSurface(handle: Long)

        @JvmStatic
        private external fun nativeSendFastInput(
            handle: Long,
            op: Int,
            flags: Int,
            aux: Int,
            f0: Float,
            f1: Float,
            f2: Float,
            f3: Float,
            f4: Float
        ): Boolean

        @JvmStatic
        private external fun nativeRebindNetwork(handle: Long): Boolean

        @JvmStatic
        private external fun nativeRebindNetworkEx(handle: Long, sameInterface: Boolean): Boolean

        @JvmStatic
        private external fun nativeGetCurrentPathLabel(handle: Long): String?

        @JvmStatic
        private external fun nativeGetNdkTelemetry(handle: Long): LongArray?

        @JvmStatic
        private external fun nativePollNdkTelemetryInto(handle: Long, out: LongArray): Boolean

        @JvmStatic
        private external fun nativeGetTransportRttMs(handle: Long): Int

        @JvmStatic
        private external fun nativeSetPeerMediaFlags(handle: Long, flags: Int): Boolean

        @JvmStatic
        private external fun nativeSetNdkVideoConfig(
            handle: Long,
            targetFps: Int,
            colorRange: Int,
            colorStandard: Int,
            colorTransfer: Int
        ): Boolean

        @JvmStatic
        private external fun nativeSetVideoUltraLowLatency(handle: Long, enabled: Boolean): Boolean

        @JvmStatic
        private external fun nativeBindDirectAaudioSink(clientHandle: Long, aaudioHandle: Long): Boolean

        @JvmStatic
        private external fun nativeTakeInboundAudioBytes(handle: Long): Long

        @JvmStatic
        private external fun nativeGetMediaTelemetrySnapshot(handle: Long): LongArray?

        @JvmStatic
        private external fun nativeAuthorizeFileTransfer(
            handle: Long,
            transferId: Long,
            maxSizeBytes: Long
        ): Boolean

        @JvmStatic
        private external fun nativeSendClientAudio(
            handle: Long,
            seq: Int,
            ptsUs: Long,
            sampleRate: Int,
            channels: Int,
            payload: ByteArray
        ): Boolean

        @JvmStatic
        private external fun nativeVerifyManifestEd25519(
            publicKey: ByteArray,
            message: ByteArray,
            signature: ByteArray
        ): Boolean

        @JvmStatic
        private external fun nativeSanitizeFilename(rawName: String): String?

        @JvmStatic
        private external fun nativeDisconnect(handle: Long)
    }
}
