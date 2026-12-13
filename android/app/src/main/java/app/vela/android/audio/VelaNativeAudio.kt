package app.vela.android.audio

/**
 * Internal seam over `VelaNativeAudio` JNI methods so pure JVM tests can verify
 * `AaudioPcmSink` fallback, LE PCM16 byte-to-short conversion, mute propagation, and close safety
 * without loading `libvela_ffi.so`.
 */
internal interface NativeAudioBridge {
    fun open(sampleRate: Int, channels: Int): Long
    fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int
    fun setMuted(handle: Long, muted: Boolean)
    fun close(handle: Long)
}

/**
 * JNI declarations matching Rust `core/vela-ffi/src/android_jni.rs` (`android_aaudio.rs`)
 * 1:1 for low-latency native AAudio output (`EXCLUSIVE` -> `SHARED` fallback with lock-free SPSC ring).
 */
object VelaNativeAudio {
    private val nativeLoaded: Boolean by lazy {
        System.loadLibrary("vela_ffi")
        true
    }

    internal val jniBridge: NativeAudioBridge = object : NativeAudioBridge {
        override fun open(sampleRate: Int, channels: Int): Long = try {
            check(nativeLoaded)
            nativeOpen(sampleRate, channels)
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

        override fun setMuted(handle: Long, muted: Boolean) {
            try {
                nativeSetMuted(handle, muted)
            } catch (_: UnsatisfiedLinkError) {
            } catch (_: Throwable) {
            }
        }

        override fun close(handle: Long) {
            try {
                nativeClose(handle)
            } catch (_: UnsatisfiedLinkError) {
            } catch (_: Throwable) {
            }
        }
    }

    @JvmStatic
    external fun nativeOpen(sampleRate: Int, channels: Int): Long

    @JvmStatic
    external fun nativeWritePcm16(handle: Long, pcm: ShortArray, count: Int): Int

    @JvmStatic
    external fun nativeSetMuted(handle: Long, muted: Boolean)

    @JvmStatic
    external fun nativeClose(handle: Long)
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
    private val maxRouteRetryAttempts: Int = DEFAULT_ROUTE_RETRY_ATTEMPTS,
    private val routeRetryIntervalMs: Long = DEFAULT_ROUTE_RETRY_INTERVAL_MS,
    private val routeRetryWindowMs: Long = DEFAULT_ROUTE_RETRY_WINDOW_MS
) : AudioPcmSink {

    private val nativeStateLock = Any()
    @Volatile
    private var nativeHandle: Long = 0L
    @Volatile
    private var nativeMuted: Boolean = false
    @Volatile
    private var usingFallback: Boolean = false
    @Volatile
    private var fallbackLatched: Boolean = false
    private var configuredRate: Int = 0
    private var configuredChannels: Int = 0
    private var shortScratch: ShortArray = ShortArray(0)
    private var routeRetryAttempts: Int = 0
    private var nextRouteRetryAtMs: Long = 0L
    private var routeRetryDeadlineMs: Long = 0L

    internal val isUsingNativeAaudio: Boolean
        get() = synchronized(nativeStateLock) { nativeHandle != 0L && !usingFallback }

    internal val isFallbackLatched: Boolean
        get() = synchronized(nativeStateLock) { usingFallback && fallbackLatched }

    override fun configure(sampleRate: Int, channels: Int): Boolean {
        val alreadyConfigured = synchronized(nativeStateLock) {
            configuredRate == sampleRate && configuredChannels == channels && (nativeHandle != 0L || usingFallback)
        }
        if (alreadyConfigured) {
            return true
        }
        release()

        val handle = bridge.open(sampleRate, channels)
        if (handle != 0L) {
            synchronized(nativeStateLock) {
                nativeHandle = handle
                nativeMuted = false
                usingFallback = false
            }
            fallbackLatched = false
            resetRouteRetryState()
            configuredRate = sampleRate
            configuredChannels = channels
            logSinkState("configured native AAudio rate=$sampleRate ch=$channels handle=$handle")
            return true
        }

        if (fallbackSink.configure(sampleRate, channels)) {
            synchronized(nativeStateLock) {
                nativeHandle = 0L
                nativeMuted = false
                usingFallback = true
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
        val inFallback = synchronized(nativeStateLock) {
            val handle = nativeHandle
            if (handle != 0L && !usingFallback) {
                if (nativeMuted) {
                    bridge.setMuted(handle, false)
                    nativeMuted = false
                }
                return true
            }
            usingFallback
        }
        return if (inFallback) fallbackSink.ensurePlaying() else false
    }

    override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
        if (size <= 0) return true
        val ch = configuredChannels.coerceIn(1, 2)
        val frameBytes = ch * 2
        val alignedBytes = (size.coerceAtMost(pcmBytes.size) / frameBytes) * frameBytes
        val sampleCount = alignedBytes / 2
        if (sampleCount <= 0) return true

        val (handle, inFallback) = synchronized(nativeStateLock) { nativeHandle to usingFallback }
        if (handle != 0L && !inFallback) {
            prepareShortScratch(pcmBytes, alignedBytes, sampleCount)
            val written = bridge.writePcm16(handle, shortScratch, sampleCount)
            if (written >= 0) {
                resetRouteRetryState()
                return true
            }
            // AAudio stream disconnected (e.g. Bluetooth / USB headset route change):
            // close dead native handle and attempt immediate reopen first; if the OS route is
            // still stabilizing, bridge audio seamlessly on AudioTrack while retrying native
            // AAudio reopen across a bounded stabilization window before permanently latching fallback.
            logSinkState("native AAudio write returned $written; attempting route reopen")
            closeNativeOnly()
            if (tryReopenNativeAndWrite(sampleCount)) {
                resetRouteRetryState()
                return true
            }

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
                synchronized(nativeStateLock) {
                    usingFallback = true
                }
                return fallbackSink.writePcm(pcmBytes, alignedBytes)
            }
            return false
        }

        if (inFallback) {
            if (!fallbackLatched && configuredRate > 0 && configuredChannels > 0) {
                val nowMs = clockMs()
                if (nowMs >= nextRouteRetryAtMs) {
                    prepareShortScratch(pcmBytes, alignedBytes, sampleCount)
                    if (tryReopenNativeAndWrite(sampleCount)) {
                        fallbackSink.pauseAndFlush()
                        fallbackSink.release()
                        fallbackLatched = false
                        resetRouteRetryState()
                        logSinkState("re-promoted back to native AAudio after route stabilization")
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

    private fun tryReopenNativeAndWrite(sampleCount: Int): Boolean {
        if (configuredRate <= 0 || configuredChannels <= 0) return false
        val reopened = bridge.open(configuredRate, configuredChannels)
        if (reopened == 0L) return false
        val retryWritten = bridge.writePcm16(reopened, shortScratch, sampleCount)
        if (retryWritten >= 0) {
            synchronized(nativeStateLock) {
                nativeHandle = reopened
                nativeMuted = false
                usingFallback = false
            }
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

    override fun pauseAndFlush() {
        val shouldFlushFallback = synchronized(nativeStateLock) {
            val handle = nativeHandle
            if (handle != 0L && !usingFallback) {
                bridge.setMuted(handle, true)
                nativeMuted = true
            }
            usingFallback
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
        }
        fallbackSink.release()
        fallbackLatched = false
        resetRouteRetryState()
        configuredRate = 0
        configuredChannels = 0
    }

    private fun closeNativeOnly() {
        val h = synchronized(nativeStateLock) {
            val prev = nativeHandle
            nativeHandle = 0L
            nativeMuted = false
            prev
        }
        if (h != 0L) {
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
