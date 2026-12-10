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
    private val fallbackSink: AudioPcmSink = AudioTrackPcmSink()
) : AudioPcmSink {

    private var nativeHandle: Long = 0L
    private var nativeMuted: Boolean = false
    private var usingFallback: Boolean = false
    private var configuredRate: Int = 0
    private var configuredChannels: Int = 0
    private var shortScratch: ShortArray = ShortArray(0)

    internal val isUsingNativeAaudio: Boolean
        get() = nativeHandle != 0L && !usingFallback

    override fun configure(sampleRate: Int, channels: Int): Boolean {
        val sameFormat = configuredRate == sampleRate && configuredChannels == channels
        if (sameFormat && (nativeHandle != 0L || usingFallback)) {
            return true
        }
        release()

        val handle = bridge.open(sampleRate, channels)
        if (handle != 0L) {
            nativeHandle = handle
            nativeMuted = false
            usingFallback = false
            configuredRate = sampleRate
            configuredChannels = channels
            logSinkState("configured native AAudio rate=$sampleRate ch=$channels handle=$handle")
            return true
        }

        if (fallbackSink.configure(sampleRate, channels)) {
            usingFallback = true
            configuredRate = sampleRate
            configuredChannels = channels
            logSinkState("native AAudio unavailable; using AudioTrack fallback rate=$sampleRate ch=$channels")
            return true
        }
        return false
    }

    override fun ensurePlaying(): Boolean {
        if (nativeHandle != 0L && !usingFallback) {
            if (nativeMuted) {
                bridge.setMuted(nativeHandle, false)
                nativeMuted = false
            }
            return true
        }
        return if (usingFallback) fallbackSink.ensurePlaying() else false
    }

    override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
        if (size <= 0) return true
        val handle = nativeHandle
        if (handle != 0L && !usingFallback) {
            val ch = configuredChannels.coerceIn(1, 2)
            val frameBytes = ch * 2
            val alignedBytes = (size.coerceAtMost(pcmBytes.size) / frameBytes) * frameBytes
            val sampleCount = alignedBytes / 2
            if (sampleCount <= 0) return true

            if (shortScratch.size < sampleCount) {
                shortScratch = ShortArray(sampleCount)
            }
            bytesLeToShorts(pcmBytes, alignedBytes, shortScratch)

            val written = bridge.writePcm16(handle, shortScratch, sampleCount)
            if (written >= 0) {
                return true
            }
            // AAudio stream disconnected (e.g. Bluetooth / USB headset route change):
            // close dead native handle and attempt one reopen on the new audio route before
            // falling back to AudioTrack so low-latency native output survives route switches.
            logSinkState("native AAudio write returned $written; attempting route reopen")
            closeNativeOnly()
            if (configuredRate > 0 && configuredChannels > 0) {
                val reopened = bridge.open(configuredRate, configuredChannels)
                if (reopened != 0L) {
                    nativeHandle = reopened
                    nativeMuted = false
                    val retryWritten = bridge.writePcm16(reopened, shortScratch, sampleCount)
                    if (retryWritten >= 0) {
                        logSinkState("reopened native AAudio after disconnect rate=$configuredRate ch=$configuredChannels handle=$reopened")
                        return true
                    }
                    logSinkState("reopened native AAudio write returned $retryWritten; falling back to AudioTrack")
                    closeNativeOnly()
                }
            }
            logSinkState("falling back to AudioTrack after AAudio disconnect")
            if (configuredRate > 0 && configuredChannels > 0 &&
                fallbackSink.configure(configuredRate, configuredChannels) &&
                fallbackSink.ensurePlaying()
            ) {
                usingFallback = true
                return fallbackSink.writePcm(pcmBytes, alignedBytes)
            }
            return false
        }

        return if (usingFallback) fallbackSink.writePcm(pcmBytes, size) else false
    }

    override fun pauseAndFlush() {
        val handle = nativeHandle
        if (handle != 0L && !usingFallback) {
            bridge.setMuted(handle, true)
            nativeMuted = true
        }
        if (usingFallback) {
            fallbackSink.pauseAndFlush()
        }
    }

    override fun release() {
        closeNativeOnly()
        fallbackSink.release()
        nativeMuted = false
        usingFallback = false
        configuredRate = 0
        configuredChannels = 0
    }

    private fun closeNativeOnly() {
        val h = nativeHandle
        nativeHandle = 0L
        nativeMuted = false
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
