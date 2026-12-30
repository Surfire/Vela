package app.vela.android.audio

import android.os.Build
import java.util.Locale
import kotlin.math.abs

/**
 * Device-quirk policy matching Google Oboe `QuirksManager`:
 * - Huawei / Honor HarmonyOS & EMUI firmware frequently grants `AAUDIO_SHARING_MODE_EXCLUSIVE`
 *   (MMAP) while outputting dead silence on built-in Histen quad-speaker pipelines.
 * - Pre-Android 12 (`API < 31`) OEM MMAP Exclusive HALs also exhibit widespread silent/corrupt quirks.
 *
 * Returning `false` opens AAudio directly in `AAUDIO_SHARING_MODE_SHARED` + `LOW_LATENCY`
 * (`USAGE_MEDIA`, AudioFlinger FAST mixer) while preserving `EXCLUSIVE` on Android 12+ non-Huawei devices.
 */
internal fun shouldAllowExclusiveAaudio(
    manufacturer: String?,
    brand: String?,
    sdkInt: Int
): Boolean {
    if (sdkInt < 31) return false
    val mfg = manufacturer?.trim()?.lowercase(Locale.ROOT).orEmpty()
    val br = brand?.trim()?.lowercase(Locale.ROOT).orEmpty()
    if (mfg.contains("huawei") || mfg.contains("honor") || br.contains("huawei") || br.contains("honor")) {
        return false
    }
    return true
}

/**
 * Internal seam over `VelaNativeAudio` JNI methods so pure JVM tests can verify
 * `AaudioPcmSink` fallback, LE PCM16 byte-to-short conversion, mute propagation, and close safety
 * without loading `libvela_ffi.so`.
 */
internal interface NativeAudioBridge {
    fun open(sampleRate: Int, channels: Int): Long
    fun open(sampleRate: Int, channels: Int, allowExclusive: Boolean): Long =
        open(sampleRate, channels)
    fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int
    fun writeOpus(handle: Long, opusBytes: ByteArray?, sampleRate: Int, channels: Int): Int = -2
    fun setMuted(handle: Long, muted: Boolean)
    fun flush(handle: Long) {}
    fun getTelemetry(handle: Long): LongArray? = null
    fun close(handle: Long)
    fun attachDirectClient(clientHandle: Long, aaudioHandle: Long): Boolean = false
}

/**
 * JNI declarations matching Rust `core/vela-ffi/src/android_jni.rs` (`android_aaudio.rs`)
 * 1:1 for low-latency native AAudio output (`EXCLUSIVE` -> `SHARED` fallback with lock-free SPSC ring)
 * and zero-JNI pure-Rust `rusty-opus` direct session attachment.
 */
object VelaNativeAudio {
    private val nativeLoaded: Boolean by lazy {
        System.loadLibrary("vela_ffi")
        true
    }

    internal val jniBridge: NativeAudioBridge = object : NativeAudioBridge {
        override fun open(sampleRate: Int, channels: Int): Long =
            open(sampleRate, channels, allowExclusive = true)

        override fun open(sampleRate: Int, channels: Int, allowExclusive: Boolean): Long = try {
            check(nativeLoaded)
            try {
                nativeOpenEx(sampleRate, channels, allowExclusive)
            } catch (_: UnsatisfiedLinkError) {
                nativeOpen(sampleRate, channels)
            }
        } catch (_: UnsatisfiedLinkError) {
            0L
        } catch (_: Throwable) {
            0L
        }

        override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = try {
            nativeWritePcm16(handle, pcm, count)
        } catch (_: UnsatisfiedLinkError) {
            -1
        } catch (_: Throwable) {
            -1
        }

        override fun writeOpus(handle: Long, opusBytes: ByteArray?, sampleRate: Int, channels: Int): Int = try {
            nativeAaudioWriteOpus(handle, opusBytes, sampleRate, channels)
        } catch (_: UnsatisfiedLinkError) {
            -2
        } catch (_: Throwable) {
            -2
        }

        override fun setMuted(handle: Long, muted: Boolean) {
            try {
                nativeSetMuted(handle, muted)
            } catch (_: UnsatisfiedLinkError) {
            } catch (_: Throwable) {
            }
        }

        override fun flush(handle: Long) {
            try {
                nativeFlush(handle)
            } catch (_: UnsatisfiedLinkError) {
            } catch (_: Throwable) {
            }
        }

        override fun getTelemetry(handle: Long): LongArray? = try {
            nativeGetTelemetry(handle)
        } catch (_: UnsatisfiedLinkError) {
            null
        } catch (_: Throwable) {
            null
        }

        override fun close(handle: Long) {
            try {
                nativeClose(handle)
            } catch (_: UnsatisfiedLinkError) {
            } catch (_: Throwable) {
            }
        }

        override fun attachDirectClient(clientHandle: Long, aaudioHandle: Long): Boolean = try {
            check(nativeLoaded)
            nativeAttachAudioDirect(clientHandle, aaudioHandle)
        } catch (_: UnsatisfiedLinkError) {
            false
        } catch (_: Throwable) {
            false
        }
    }

    /**
     * Attaches a live native AAudio handle directly onto a Rust QUIC client session handle so
     * matching 1.0x desktop audio frames decode via pure-Rust `rusty-opus` straight into the
     * lock-free SPSC ring with zero JNI hops. Pass `aaudioHandle = 0L` (or call [detachAudioDirect])
     * to detach cleanly back to the JVM `onAudioFrame` path.
     */
    fun attachAudioDirect(clientHandle: Long, aaudioHandle: Long): Boolean {
        if (clientHandle <= 0L) return false
        return jniBridge.attachDirectClient(clientHandle, aaudioHandle)
    }

    fun detachAudioDirect(clientHandle: Long): Boolean {
        if (clientHandle <= 0L) return false
        return jniBridge.attachDirectClient(clientHandle, 0L)
    }

    @JvmStatic
    external fun nativeOpen(sampleRate: Int, channels: Int): Long

    @JvmStatic
    external fun nativeOpenEx(sampleRate: Int, channels: Int, allowExclusive: Boolean): Long

    @JvmStatic
    external fun nativeWritePcm16(handle: Long, pcm: ShortArray, count: Int): Int

    @JvmStatic
    external fun nativeAaudioWriteOpus(handle: Long, opusBytes: ByteArray?, sampleRate: Int, channels: Int): Int

    @JvmStatic
    external fun nativeSetMuted(handle: Long, muted: Boolean)

    @JvmStatic
    external fun nativeFlush(handle: Long)

    @JvmStatic
    external fun nativeGetTelemetry(handle: Long): LongArray?

    @JvmStatic
    external fun nativeClose(handle: Long)

    @JvmStatic
    external fun nativeAttachAudioDirect(clientHandle: Long, aaudioHandle: Long): Boolean
}

/**
 * Low-latency native AAudio [AudioPcmSink] backed by Rust `AaudioPcmSink` (`libaaudio.so` via `dlopen`).
 *
 * Zero-failure fallback contract:
 * - Attempts native AAudio first (`nativeOpen(sampleRate, channels)`).
 * - If AAudio is unavailable (`handle == 0L`) or reports a stream disconnect (`nativeWritePcm16 < 0`),
 *   immediately closes the dead AAudio handle and seamlessly falls back to [fallbackSink]
 *   ([AudioTrackPcmSink]) without dropping the active audio session.
 */
internal class AaudioPcmSink(
    private val bridge: NativeAudioBridge = VelaNativeAudio.jniBridge,
    private val fallbackSink: AudioPcmSink = AudioTrackPcmSink(),
    private val clockMs: () -> Long = { System.nanoTime() / 1_000_000L },
    private val sleepMs: (Long) -> Unit = { ms -> Thread.sleep(ms) },
    private val maxRouteRetryAttempts: Int = DEFAULT_ROUTE_RETRY_ATTEMPTS,
    private val routeRetryIntervalMs: Long = DEFAULT_ROUTE_RETRY_INTERVAL_MS,
    private val routeRetryWindowMs: Long = DEFAULT_ROUTE_RETRY_WINDOW_MS,
    private val allowExclusive: Boolean = shouldAllowExclusiveAaudio(
        manufacturer = Build.MANUFACTURER,
        brand = Build.BRAND,
        sdkInt = Build.VERSION.SDK_INT
    )
) : AudioPcmSink {

    private val nativeStateLock = Any()
    @Volatile
    private var nativeHandle: Long = 0L
    @Volatile
    private var attachedClientHandle: Long = 0L
    @Volatile
    private var directAudioAttached: Boolean = false
    @Volatile
    private var nativeMuted: Boolean = false
    @Volatile
    private var usingFallback: Boolean = false
    @Volatile
    private var fallbackConfigured: Boolean = false
    @Volatile
    private var fallbackLatched: Boolean = false
    @Volatile
    private var playbackSpeed: Float = VelaAudioPlayer.DEFAULT_PLAYBACK_SPEED
    @Volatile
    private var speedFallbackActive: Boolean = false
    @Volatile
    private var speechFallbackActive: Boolean = false
    @Volatile
    private var nativeOpusDisabled: Boolean = false
    private var configuredRate: Int = 0
    private var configuredChannels: Int = 0
    private var shortScratch: ShortArray = ShortArray(0)
    private var routeRetryAttempts: Int = 0
    private var nextRouteRetryAtMs: Long = 0L
    private var routeRetryDeadlineMs: Long = 0L
    private var fullRingDropCount: Long = 0L

    @Volatile
    private var nativeHandleChangedListener: ((Long) -> Unit)? = null

    internal val isUsingNativeAaudio: Boolean
        get() = synchronized(nativeStateLock) { nativeHandle != 0L && !usingFallback }

    internal val isDirectAudioAttached: Boolean
        get() = synchronized(nativeStateLock) {
            directAudioAttached && attachedClientHandle != 0L && nativeHandle != 0L && !usingFallback
        }

    internal val isUsingFallback: Boolean
        get() = synchronized(nativeStateLock) { usingFallback }

    internal val isFallbackLatched: Boolean
        get() = synchronized(nativeStateLock) { usingFallback && fallbackLatched }

    internal val fullRingDrops: Long
        get() = synchronized(nativeStateLock) { fullRingDropCount }

    /**
     * Attaches the live native AAudio stream directly onto a Rust QUIC client handle for zero-JNI
     * pure-Rust `rusty-opus` decoding -> single adaptive SPSC ring -> AAudio. Returns `false`
     * cleanly when variable playback speed, Live speech format, or AudioTrack fallback is active.
     */
    internal fun attachDirectClient(
        clientHandle: Long,
        sampleRate: Int = VelaAudioPlayer.DEFAULT_SAMPLE_RATE,
        channels: Int = VelaAudioPlayer.DEFAULT_CHANNELS,
        initialMuted: Boolean = nativeMuted
    ): Boolean {
        if (clientHandle <= 0L) {
            detachDirectClient()
            return false
        }
        if (needsAudioTrackSink(sampleRate, channels)) {
            detachDirectClient()
            return false
        }
        if (!configure(sampleRate, channels)) {
            return false
        }
        var prevClientToDetach = 0L
        var handleToAttach = 0L
        synchronized(nativeStateLock) {
            if (usingFallback || nativeHandle == 0L) {
                return false
            }
            nativeMuted = initialMuted
            bridge.setMuted(nativeHandle, initialMuted)
            if (directAudioAttached && attachedClientHandle == clientHandle) {
                return true
            }
            if (attachedClientHandle != 0L && attachedClientHandle != clientHandle) {
                prevClientToDetach = attachedClientHandle
            }
            handleToAttach = nativeHandle
        }
        if (prevClientToDetach != 0L) {
            bridge.attachDirectClient(prevClientToDetach, 0L)
        }
        val attached = bridge.attachDirectClient(clientHandle, handleToAttach)
        synchronized(nativeStateLock) {
            if (attached && nativeHandle == handleToAttach && !usingFallback) {
                attachedClientHandle = clientHandle
                directAudioAttached = true
                return true
            }
            if (attached) {
                // Stream closed/switched concurrently while attach was in flight; undo attachment.
                bridge.attachDirectClient(clientHandle, 0L)
            }
            if (attachedClientHandle == prevClientToDetach) {
                attachedClientHandle = 0L
            }
            directAudioAttached = false
            return false
        }
    }

    internal fun detachDirectClient() {
        val prevClient = synchronized(nativeStateLock) {
            val prev = attachedClientHandle
            attachedClientHandle = 0L
            directAudioAttached = false
            prev
        }
        if (prevClient != 0L) {
            bridge.attachDirectClient(prevClient, 0L)
        }
    }

    /**
     * Propagates mute/unmute directly to the live Rust AAudio handle (single `AtomicBool` store).
     */
    override fun setDirectMuted(muted: Boolean) {
        synchronized(nativeStateLock) {
            nativeMuted = muted
            val handle = nativeHandle
            if (handle != 0L && !usingFallback) {
                bridge.setMuted(handle, muted)
            }
        }
    }

    override fun currentNativeHandle(): Long = synchronized(nativeStateLock) {
        if (nativeHandle != 0L && !usingFallback && !speedFallbackActive && !speechFallbackActive) {
            nativeHandle
        } else {
            0L
        }
    }

    override fun getNativeTelemetry(): LongArray? {
        val handle = synchronized(nativeStateLock) {
            if (nativeHandle != 0L && !usingFallback) nativeHandle else 0L
        }
        return if (handle != 0L) bridge.getTelemetry(handle) else null
    }

    override fun setNativeHandleChangedListener(listener: ((Long) -> Unit)?) {
        nativeHandleChangedListener = listener
    }

    private fun notifyNativeHandleChanged(handle: Long) {
        try {
            nativeHandleChangedListener?.invoke(handle)
        } catch (_: Throwable) {
        }
    }

    override fun supportsNativeOpus(): Boolean = synchronized(nativeStateLock) {
        nativeHandle != 0L &&
            !usingFallback &&
            !nativeOpusDisabled &&
            !speedFallbackActive &&
            !speechFallbackActive &&
            !needsSpeedFallback()
    }

    private fun needsSpeedFallback(rate: Float = playbackSpeed): Boolean =
        abs(rate - VelaAudioPlayer.DEFAULT_PLAYBACK_SPEED) > 0.01f

    private fun needsAudioTrackSink(
        sampleRate: Int,
        channels: Int,
        rate: Float = playbackSpeed
    ): Boolean = needsSpeedFallback(rate) || VelaAudioPlayer.isLiveSpeechFormat(sampleRate, channels)

    override fun setPlaybackSpeed(rate: Float) {
        val clamped = VelaAudioPlayer.sanitizePlaybackSpeed(rate)
        playbackSpeed = clamped
        fallbackSink.setPlaybackSpeed(clamped)
        val needFallback = needsSpeedFallback(clamped)
        var closedHandle = 0L
        var detachedClient = 0L
        synchronized(nativeStateLock) {
            speedFallbackActive = needFallback
            if (needFallback && (nativeHandle != 0L || attachedClientHandle != 0L)) {
                detachedClient = attachedClientHandle
                attachedClientHandle = 0L
                directAudioAttached = false
                if (nativeHandle != 0L) {
                    closedHandle = nativeHandle
                    nativeHandle = 0L
                    nativeMuted = false
                    usingFallback = true
                    fallbackConfigured = false
                }
            }
        }
        if (detachedClient != 0L) {
            bridge.attachDirectClient(detachedClient, 0L)
        }
        if (closedHandle != 0L) {
            notifyNativeHandleChanged(0L)
            bridge.close(closedHandle)
            // Defer fallbackSink.configure(...) until real PCM arrives so changing playback speed
            // before 24kHz Live speech arrives never spawns a starved 48kHz zombie AudioTrack.
            logSinkState("deferred AAudio->AudioTrack switch for ${clamped}x playback speed until next frame")
        }
    }

    override fun configure(sampleRate: Int, channels: Int): Boolean {
        val wantAudioTrack = needsAudioTrackSink(sampleRate, channels)
        val alreadyConfigured = synchronized(nativeStateLock) {
            configuredRate == sampleRate &&
                configuredChannels == channels &&
                (
                    (!wantAudioTrack && nativeHandle != 0L && !usingFallback) ||
                        (usingFallback && fallbackConfigured && (wantAudioTrack || fallbackLatched))
                    )
        }
        if (alreadyConfigured) {
            if (synchronized(nativeStateLock) { usingFallback }) {
                fallbackSink.setPlaybackSpeed(playbackSpeed)
            }
            return true
        }
        release()

        if (wantAudioTrack) {
            val isSpeech = VelaAudioPlayer.isLiveSpeechFormat(sampleRate, channels)
            if (fallbackSink.configure(sampleRate, channels)) {
                fallbackSink.setPlaybackSpeed(playbackSpeed)
                synchronized(nativeStateLock) {
                    nativeHandle = 0L
                    nativeMuted = false
                    usingFallback = true
                    fallbackConfigured = true
                    speedFallbackActive = needsSpeedFallback()
                    speechFallbackActive = isSpeech
                }
                fallbackLatched = false
                resetRouteRetryState()
                configuredRate = sampleRate
                configuredChannels = channels
                logSinkState(
                    if (isSpeech) {
                        "live speech rate=$sampleRate ch=$channels speed=${playbackSpeed}x; using speech-tuned AudioTrack"
                    } else {
                        "variable speed=${playbackSpeed}x; using AudioTrack fallback rate=$sampleRate ch=$channels"
                    }
                )
                return true
            }
            return false
        }

        val handle = bridge.open(sampleRate, channels, allowExclusive)
        if (handle != 0L) {
            synchronized(nativeStateLock) {
                nativeHandle = handle
                nativeMuted = false
                usingFallback = false
                fallbackConfigured = false
                speedFallbackActive = false
                speechFallbackActive = false
                nativeOpusDisabled = false
            }
            fallbackLatched = false
            resetRouteRetryState()
            configuredRate = sampleRate
            configuredChannels = channels
            logSinkState("configured native AAudio rate=$sampleRate ch=$channels handle=$handle")
            notifyNativeHandleChanged(handle)
            return true
        }

        if (fallbackSink.configure(sampleRate, channels)) {
            fallbackSink.setPlaybackSpeed(playbackSpeed)
            synchronized(nativeStateLock) {
                nativeHandle = 0L
                nativeMuted = false
                usingFallback = true
                fallbackConfigured = true
                speedFallbackActive = false
                speechFallbackActive = false
            }
            fallbackLatched = true
            resetRouteRetryState()
            configuredRate = sampleRate
            configuredChannels = channels
            logSinkState("native AAudio unavailable; using AudioTrack fallback rate=$sampleRate ch=$channels")
            return true
        }
        return false
    }

    override fun ensurePlaying(): Boolean {
        val (inFallback, needsLazyConfig, sr, ch) = synchronized(nativeStateLock) {
            val handle = nativeHandle
            if (handle != 0L && !usingFallback) {
                if (nativeMuted) {
                    bridge.setMuted(handle, false)
                    nativeMuted = false
                }
                return true
            }
            Quad(usingFallback, usingFallback && !fallbackConfigured, configuredRate, configuredChannels)
        }
        if (!inFallback) return false
        if (needsLazyConfig) {
            if (sr <= 0 || ch <= 0 || !fallbackSink.configure(sr, ch)) return false
            fallbackSink.setPlaybackSpeed(playbackSpeed)
            synchronized(nativeStateLock) {
                fallbackConfigured = true
            }
        }
        return fallbackSink.ensurePlaying()
    }

    private data class Quad(val a: Boolean, val b: Boolean, val c: Int, val d: Int)

    override fun writeOpus(opusBytes: ByteArray?): Boolean {
        if (opusBytes != null && opusBytes.isEmpty()) return true
        var nativeHandled = false
        var bridgeErrCode = 0
        var fullRingRetries = 0
        var reopenedHandleToNotify = -1L
        while (true) {
            var retryAfterSleep = false
            var unsupportedDecode = false
            synchronized(nativeStateLock) {
                val handle = nativeHandle
                if (handle == 0L || usingFallback || nativeOpusDisabled) {
                    return false
                }
                val sr = configuredRate
                val ch = configuredChannels
                if (sr <= 0 || ch <= 0) {
                    return false
                }
                val written = bridge.writeOpus(handle, opusBytes, sr, ch)
                if (written > 0) {
                    resetRouteRetryState()
                    nativeHandled = true
                } else if (written == 0) {
                    if (fullRingRetries < MAX_FULL_RING_RETRIES) {
                        retryAfterSleep = true
                    } else {
                        fullRingDropCount += 1
                        if (fullRingDropCount == 1L || fullRingDropCount % 25L == 0L) {
                            logSinkState("native AAudio Opus SPSC ring full after $MAX_FULL_RING_RETRIES retries (drops=$fullRingDropCount)")
                        }
                        nativeHandled = true
                    }
                } else if (written == NATIVE_OPUS_UNSUPPORTED_OR_DECODE_ERR) {
                    // AAudio stream is still alive; disable native Opus fast-path so caller falls back
                    // cleanly to MediaCodec Opus -> writePcm() on this active AAudio handle.
                    nativeOpusDisabled = true
                    unsupportedDecode = true
                } else {
                    // Stream disconnected/stopped (-1): close dead handle and attempt immediate reopen.
                    bridgeErrCode = written
                    nativeHandle = 0L
                    nativeMuted = false
                    bridge.close(handle)
                    if (tryReopenNativeAndWriteOpusLocked(opusBytes)) {
                        resetRouteRetryState()
                        nativeHandled = true
                        reopenedHandleToNotify = nativeHandle
                    } else if (nativeHandle != 0L && nativeOpusDisabled) {
                        // Reopened AAudio handle is healthy, only native Opus decode returned -2:
                        // keep AAudio active for MediaCodec -> writePcm() without leaking handle or falling back to AudioTrack.
                        resetRouteRetryState()
                        bridgeErrCode = 0
                        unsupportedDecode = true
                        reopenedHandleToNotify = nativeHandle
                    } else {
                        reopenedHandleToNotify = 0L
                    }
                }
            }
            if (reopenedHandleToNotify >= 0L) {
                val toNotify = reopenedHandleToNotify
                reopenedHandleToNotify = -1L
                notifyNativeHandleChanged(toNotify)
            }
            if (unsupportedDecode) {
                logSinkState("native AAudio Opus decode returned -2; falling back to MediaCodec Opus on active AAudio sink")
                return false
            }
            if (!retryAfterSleep) break
            fullRingRetries += 1
            try {
                sleepMs(FULL_RING_RETRY_SLEEP_MS)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                break
            }
        }
        if (nativeHandled) {
            return true
        }
        if (bridgeErrCode < 0) {
            // AAudio stream disconnected and immediate reopen failed: bridge audio via AudioTrack
            // while retrying native AAudio reopen across the bounded stabilization window, and return
            // false so caller decodes this packet via MediaCodec into writePcm().
            logSinkState("native AAudio Opus write returned $bridgeErrCode; transitioning to AudioTrack bridge")
            val nowMs = clockMs()
            routeRetryAttempts = 1
            nextRouteRetryAtMs = nowMs + routeRetryIntervalMs
            routeRetryDeadlineMs = nowMs + routeRetryWindowMs
            fallbackLatched = routeRetryAttempts >= maxRouteRetryAttempts.coerceAtLeast(1)
            synchronized(nativeStateLock) {
                usingFallback = true
                fallbackConfigured = false
            }
        }
        return false
    }

    override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
        if (size <= 0) return true
        val ch = configuredChannels.coerceIn(1, 2)
        val frameBytes = ch * 2
        val alignedBytes = (size.coerceAtMost(pcmBytes.size) / frameBytes) * frameBytes
        val sampleCount = alignedBytes / 2
        if (sampleCount <= 0) return true

        var inFallback = false
        var nativeHandled = false
        var bridgeErrCode = 0
        var reattachClientHandle = 0L
        var reattachNativeHandle = 0L
        var reopenedHandleToNotify = -1L
        synchronized(nativeStateLock) {
            val handle = nativeHandle
            inFallback = usingFallback
            if (handle != 0L && !inFallback) {
                prepareShortScratch(pcmBytes, alignedBytes, sampleCount)
                val written = bridge.writePcm16(handle, shortScratch, sampleCount)
                if (written > 0) {
                    resetRouteRetryState()
                    nativeHandled = true
                } else if (written == 0) {
                    // Non-blocking full-ring drop: NEVER sleep on the urgent-audio worker thread.
                    fullRingDropCount += 1
                    if (fullRingDropCount == 1L || fullRingDropCount % 25L == 0L) {
                        logSinkState("native AAudio SPSC ring full (immediate drop, drops=$fullRingDropCount)")
                    }
                    nativeHandled = true
                } else {
                    bridgeErrCode = written
                    nativeHandle = 0L
                    nativeMuted = false
                    directAudioAttached = false
                    bridge.close(handle)
                    if (tryReopenNativeAndWriteLocked(sampleCount)) {
                        resetRouteRetryState()
                        if (attachedClientHandle != 0L && nativeHandle != 0L) {
                            reattachClientHandle = attachedClientHandle
                            reattachNativeHandle = nativeHandle
                        }
                        nativeHandled = true
                        reopenedHandleToNotify = nativeHandle
                    } else {
                        reopenedHandleToNotify = 0L
                    }
                }
            }
        }
        if (reopenedHandleToNotify >= 0L) {
            notifyNativeHandleChanged(reopenedHandleToNotify)
        }
        if (reattachClientHandle != 0L && reattachNativeHandle != 0L) {
            if (bridge.attachDirectClient(reattachClientHandle, reattachNativeHandle)) {
                synchronized(nativeStateLock) {
                    if (nativeHandle == reattachNativeHandle && attachedClientHandle == reattachClientHandle) {
                        directAudioAttached = true
                    }
                }
            }
        }
        if (nativeHandled) {
            return true
        }

        if (!inFallback && bridgeErrCode < 0) {
            // AAudio stream disconnected (e.g. Bluetooth / USB headset route change):
            // dead native handle was closed and immediate reopen failed; bridge audio seamlessly on
            // AudioTrack while retrying native AAudio reopen across a bounded stabilization window.
            logSinkState("native AAudio write returned $bridgeErrCode; attempting route reopen")
            val nowMs = clockMs()
            routeRetryAttempts = 1
            nextRouteRetryAtMs = nowMs + routeRetryIntervalMs
            routeRetryDeadlineMs = nowMs + routeRetryWindowMs
            fallbackLatched = routeRetryAttempts >= maxRouteRetryAttempts.coerceAtLeast(1)
            logSinkState(
                if (fallbackLatched) {
                    "falling back permanently to AudioTrack after AAudio disconnect"
                } else {
                    "bridging audio via AudioTrack while retrying AAudio route reopen (attempt 1/$maxRouteRetryAttempts)"
                }
            )
            if (configuredRate > 0 && configuredChannels > 0 &&
                fallbackSink.configure(configuredRate, configuredChannels) &&
                fallbackSink.ensurePlaying()
            ) {
                fallbackSink.setPlaybackSpeed(playbackSpeed)
                synchronized(nativeStateLock) {
                    usingFallback = true
                    fallbackConfigured = true
                }
                return fallbackSink.writePcm(pcmBytes, alignedBytes)
            }
            return false
        }

        if (inFallback) {
            val needsLazyConfig = synchronized(nativeStateLock) { usingFallback && !fallbackConfigured }
            if (needsLazyConfig) {
                if (configuredRate <= 0 || configuredChannels <= 0 ||
                    !fallbackSink.configure(configuredRate, configuredChannels) ||
                    !fallbackSink.ensurePlaying()
                ) {
                    return false
                }
                fallbackSink.setPlaybackSpeed(playbackSpeed)
                synchronized(nativeStateLock) {
                    fallbackConfigured = true
                }
            }
            if (!fallbackLatched &&
                !speedFallbackActive &&
                !speechFallbackActive &&
                !needsAudioTrackSink(configuredRate, configuredChannels) &&
                configuredRate > 0 &&
                configuredChannels > 0
            ) {
                val nowMs = clockMs()
                if (nowMs >= nextRouteRetryAtMs) {
                    val repromotedHandle = synchronized(nativeStateLock) {
                        prepareShortScratch(pcmBytes, alignedBytes, sampleCount)
                        if (tryReopenNativeAndWriteLocked(sampleCount)) nativeHandle else 0L
                    }
                    if (repromotedHandle != 0L) {
                        fallbackSink.pauseAndFlush()
                        fallbackSink.release()
                        synchronized(nativeStateLock) {
                            fallbackConfigured = false
                        }
                        fallbackLatched = false
                        resetRouteRetryState()
                        logSinkState("re-promoted back to native AAudio after route stabilization")
                        notifyNativeHandleChanged(repromotedHandle)
                        return true
                    }
                    routeRetryAttempts += 1
                    if (routeRetryAttempts >= maxRouteRetryAttempts.coerceAtLeast(1) || nowMs >= routeRetryDeadlineMs) {
                        fallbackLatched = true
                        logSinkState("AAudio route retry window exhausted ($routeRetryAttempts attempts); latching AudioTrack fallback")
                    } else {
                        nextRouteRetryAtMs = nowMs + routeRetryIntervalMs
                    }
                }
            }
            return fallbackSink.writePcm(pcmBytes, alignedBytes)
        }

        return false
    }

    private fun prepareShortScratch(pcmBytes: ByteArray, alignedBytes: Int, sampleCount: Int) {
        if (shortScratch.size < sampleCount) {
            shortScratch = ShortArray(sampleCount)
        }
        bytesLeToShorts(pcmBytes, alignedBytes, shortScratch)
    }

    private fun tryReopenNativeAndWriteOpusLocked(opusBytes: ByteArray?): Boolean {
        if (configuredRate <= 0 || configuredChannels <= 0) return false
        val reopened = bridge.open(configuredRate, configuredChannels, allowExclusive)
        if (reopened == 0L) return false
        val retryWritten = bridge.writeOpus(reopened, opusBytes, configuredRate, configuredChannels)
        if (retryWritten >= 0) {
            nativeHandle = reopened
            nativeMuted = false
            usingFallback = false
            logSinkState("reopened native AAudio (Opus) after disconnect rate=$configuredRate ch=$configuredChannels handle=$reopened")
            return true
        }
        if (retryWritten == NATIVE_OPUS_UNSUPPORTED_OR_DECODE_ERR) {
            nativeHandle = reopened
            nativeMuted = false
            usingFallback = false
            nativeOpusDisabled = true
            logSinkState("reopened native AAudio after disconnect but Opus returned -2; falling back to MediaCodec")
            return false
        }
        logSinkState("reopened native AAudio Opus write returned $retryWritten")
        bridge.close(reopened)
        return false
    }

    private fun tryReopenNativeAndWriteLocked(sampleCount: Int): Boolean {
        if (configuredRate <= 0 || configuredChannels <= 0) return false
        val reopened = bridge.open(configuredRate, configuredChannels, allowExclusive)
        if (reopened == 0L) return false
        val retryWritten = bridge.writePcm16(reopened, shortScratch, sampleCount)
        if (retryWritten >= 0) {
            nativeHandle = reopened
            nativeMuted = false
            usingFallback = false
            logSinkState("reopened native AAudio after disconnect rate=$configuredRate ch=$configuredChannels handle=$reopened")
            return true
        }
        logSinkState("reopened native AAudio write returned $retryWritten")
        bridge.close(reopened)
        return false
    }

    private fun resetRouteRetryState() {
        routeRetryAttempts = 0
        nextRouteRetryAtMs = 0L
        routeRetryDeadlineMs = 0L
    }

    override fun drainAndStop() {
        val shouldDrainFallback = synchronized(nativeStateLock) { usingFallback && fallbackConfigured }
        if (shouldDrainFallback) {
            fallbackSink.drainAndStop()
        }
    }

    override fun pauseAndFlush() {
        val shouldFlushFallback = synchronized(nativeStateLock) {
            val handle = nativeHandle
            if (handle != 0L && !usingFallback) {
                bridge.setMuted(handle, true)
                bridge.flush(handle)
                nativeMuted = true
            }
            usingFallback && fallbackConfigured
        }
        if (shouldFlushFallback) {
            fallbackSink.pauseAndFlush()
        }
    }

    override fun release() {
        closeNativeOnly()
        synchronized(nativeStateLock) {
            nativeMuted = false
            usingFallback = false
            fallbackConfigured = false
            speedFallbackActive = false
            speechFallbackActive = false
            nativeOpusDisabled = false
        }
        fallbackSink.release()
        fallbackLatched = false
        resetRouteRetryState()
        configuredRate = 0
        configuredChannels = 0
    }

    private fun closeNativeOnly() {
        val (prevClient, h) = synchronized(nativeStateLock) {
            val client = attachedClientHandle
            val prev = nativeHandle
            attachedClientHandle = 0L
            directAudioAttached = false
            nativeHandle = 0L
            nativeMuted = false
            client to prev
        }
        if (prevClient != 0L) {
            bridge.attachDirectClient(prevClient, 0L)
        }
        if (h != 0L) {
            notifyNativeHandleChanged(0L)
            bridge.close(h)
        }
    }

    private fun logSinkState(msg: String) {
        try {
            android.util.Log.w("VelaAudio", msg)
        } catch (_: Throwable) {
            // Pure JVM unit test environment has no Android Log runtime.
        }
    }

    companion object {
        internal const val DEFAULT_ROUTE_RETRY_ATTEMPTS: Int = 5
        internal const val DEFAULT_ROUTE_RETRY_INTERVAL_MS: Long = 150L
        internal const val DEFAULT_ROUTE_RETRY_WINDOW_MS: Long = 1_200L
        internal const val MAX_FULL_RING_RETRIES: Int = 3
        internal const val FULL_RING_RETRY_SLEEP_MS: Long = 4L
        internal const val NATIVE_OPUS_UNSUPPORTED_OR_DECODE_ERR: Int = -2

        internal fun bytesLeToShorts(src: ByteArray, byteCount: Int, dst: ShortArray) {
            val samples = byteCount / 2
            for (i in 0 until samples) {
                val lo = src[i * 2].toInt() and 0xFF
                val hi = src[i * 2 + 1].toInt()
                dst[i] = ((hi shl 8) or lo).toShort()
            }
        }
    }
}
