package app.vela.android.audio

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Process
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Low-latency remote audio player supporting:
 * - codec = 1: Opus 48kHz stereo via native Android `MediaCodec("audio/opus")` (zero third-party libopus)
 * - codec = 2: Direct PCM16 little-endian passthrough
 *
 * Uses `AudioTrack.PERFORMANCE_MODE_LOW_LATENCY` with `USAGE_MEDIA` so physical phone Volume +/-
 * buttons control playback smoothly via `SessionActivity.volumeControlStream = STREAM_MUSIC`.
 *
 * Threading invariant:
 * - `setMuted()` NEVER acquires `hwLock` on the UI thread; it flips lock-free `AtomicBoolean` flags
 *   and wakes `runAudioLoop`, which pauses/flushes `AudioTrack` & `MediaCodec` off the UI thread.
 */
class VelaAudioPlayer(initialMuted: Boolean = false) {

    private data class AudioPacket(
        val seq: Int,
        val ptsUs: Long,
        val sampleRate: Int,
        val channels: Int,
        val codec: Int,
        val payload: ByteArray,
        val isControlWake: Boolean = false
    )

    private val queue = ArrayBlockingQueue<AudioPacket>(MAX_QUEUE_PACKETS)
    private val released = AtomicBoolean(false)
    private val muted = AtomicBoolean(initialMuted)
    private val flushRequested = AtomicBoolean(false)
    private val pauseAndFlushTrackRequested = AtomicBoolean(false)

    private val hwLock = Any()
    private var workerThread: Thread? = null
    private var audioTrack: AudioTrack? = null
    private var opusDecoder: MediaCodec? = null
    private var activeCodec: Int = 0
    private var activeSampleRate: Int = 0
    private var activeChannels: Int = 0
    private var pcmScratch: ByteArray = ByteArray(0)

    fun isMuted(): Boolean = muted.get()

    /**
     * Lock-free UI-safe mute toggle. Never blocks on `hwLock` or `AudioTrack.write(...)`.
     */
    fun setMuted(muted: Boolean) {
        val prev = this.muted.getAndSet(muted)
        if (muted && !prev) {
            queue.clear()
            flushRequested.set(true)
            pauseAndFlushTrackRequested.set(true)
            // Wake the audio thread promptly if it is parked in `queue.poll(...)`.
            queue.offer(CONTROL_WAKE_PACKET)
        }
    }

    fun enqueueFrame(
        seq: Int,
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        codec: Int,
        payload: ByteArray
    ) {
        if (released.get() || muted.get() || payload.isEmpty()) return
        if (codec != CODEC_OPUS && codec != CODEC_PCM16) return
        val normalizedRate = if (sampleRate in 8_000..192_000) sampleRate else DEFAULT_SAMPLE_RATE
        val normalizedChannels = channels.coerceIn(1, 2)

        ensureWorkerStarted()
        val packet = AudioPacket(
            seq = seq,
            ptsUs = ptsUs,
            sampleRate = normalizedRate,
            channels = normalizedChannels,
            codec = codec,
            payload = payload
        )
        // Drop oldest packet on overflow so playback latency stays bounded instead of drifting.
        while (!queue.offer(packet)) {
            if (queue.poll() == null) break
        }
    }

    fun release() {
        if (!released.compareAndSet(false, true)) return
        queue.clear()
        queue.offer(CONTROL_WAKE_PACKET)
        val thread = synchronized(hwLock) {
            val t = workerThread
            workerThread = null
            t
        }
        thread?.interrupt()
        try {
            thread?.join(250L)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        synchronized(hwLock) {
            releaseHardwareLocked()
        }
    }

    private fun ensureWorkerStarted() {
        if (workerThread != null) return
        synchronized(hwLock) {
            if (workerThread != null || released.get()) return
            val t = Thread({ runAudioLoop() }, "vela-audio-player").apply {
                isDaemon = true
            }
            workerThread = t
            t.start()
        }
    }

    private fun handlePendingPauseAndFlushLocked() {
        if (!pauseAndFlushTrackRequested.getAndSet(false)) return
        try {
            audioTrack?.let { track ->
                if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                    track.pause()
                }
                track.flush()
            }
        } catch (_: Throwable) {
        }
        if (flushRequested.getAndSet(false)) {
            try {
                opusDecoder?.flush()
            } catch (_: Throwable) {
            }
        }
    }

    private fun runAudioLoop() {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        } catch (_: Throwable) {
        }

        val bufferInfo = MediaCodec.BufferInfo()
        try {
            while (!released.get() && !Thread.currentThread().isInterrupted) {
                if (pauseAndFlushTrackRequested.get()) {
                    synchronized(hwLock) {
                        handlePendingPauseAndFlushLocked()
                    }
                }

                val packet = try {
                    queue.poll(100L, TimeUnit.MILLISECONDS)
                } catch (_: InterruptedException) {
                    break
                }

                if (pauseAndFlushTrackRequested.get()) {
                    synchronized(hwLock) {
                        handlePendingPauseAndFlushLocked()
                    }
                }

                if (packet == null || packet.isControlWake) continue
                if (released.get() || muted.get()) continue

                synchronized(hwLock) {
                    handlePendingPauseAndFlushLocked()
                    if (released.get() || muted.get()) return@synchronized
                    if (flushRequested.getAndSet(false)) {
                        try {
                            opusDecoder?.flush()
                        } catch (_: Throwable) {
                        }
                    }
                    if (!ensurePipelineLocked(packet.codec, packet.sampleRate, packet.channels)) {
                        return@synchronized
                    }
                    val track = audioTrack ?: return@synchronized
                    if (track.playState != AudioTrack.PLAYSTATE_PLAYING) {
                        try {
                            track.play()
                        } catch (_: Throwable) {
                            releaseHardwareLocked()
                            return@synchronized
                        }
                    }

                    when (packet.codec) {
                        CODEC_PCM16 -> writePcmLocked(track, packet.payload, packet.payload.size)
                        CODEC_OPUS -> decodeAndPlayOpusLocked(packet, track, bufferInfo)
                    }
                }
            }
        } finally {
            synchronized(hwLock) {
                releaseHardwareLocked()
            }
        }
    }

    private fun ensurePipelineLocked(codec: Int, sampleRate: Int, channels: Int): Boolean {
        val formatChanged = activeCodec != codec ||
            activeSampleRate != sampleRate ||
            activeChannels != channels

        if (!formatChanged && audioTrack != null && (codec == CODEC_PCM16 || opusDecoder != null)) {
            return true
        }

        releaseHardwareLocked()
        return try {
            val channelMask = if (channels == 1) {
                AudioFormat.CHANNEL_OUT_MONO
            } else {
                AudioFormat.CHANNEL_OUT_STEREO
            }
            val minBuf = AudioTrack.getMinBufferSize(
                sampleRate,
                channelMask,
                AudioFormat.ENCODING_PCM_16BIT
            )
            if (minBuf <= 0) return false

            val bufferBytes = computeLowLatencyBufferSize(minBuf, sampleRate, channels)
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_UNKNOWN)
                .build()
            val format = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(sampleRate)
                .setChannelMask(channelMask)
                .build()
            val track = AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(format)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .setBufferSizeInBytes(bufferBytes)
                .build()

            if (track.state != AudioTrack.STATE_INITIALIZED) {
                track.release()
                return false
            }

            if (codec == CODEC_OPUS) {
                val mediaFormat = MediaFormat.createAudioFormat(
                    MediaFormat.MIMETYPE_AUDIO_OPUS,
                    sampleRate,
                    channels
                ).apply {
                    setByteBuffer("csd-0", ByteBuffer.wrap(buildOpusHeadCsd0(sampleRate, channels)))
                    setByteBuffer("csd-1", ByteBuffer.wrap(buildOpusPreSkipCsd1()))
                    setByteBuffer("csd-2", ByteBuffer.wrap(buildOpusSeekPrerollCsd2()))
                }
                val decoder = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
                decoder.configure(mediaFormat, null, null, 0)
                decoder.start()
                opusDecoder = decoder
            }

            track.play()
            audioTrack = track
            activeCodec = codec
            activeSampleRate = sampleRate
            activeChannels = channels
            true
        } catch (_: Throwable) {
            releaseHardwareLocked()
            false
        }
    }

    private fun decodeAndPlayOpusLocked(
        packet: AudioPacket,
        track: AudioTrack,
        bufferInfo: MediaCodec.BufferInfo
    ) {
        val decoder = opusDecoder ?: return
        try {
            val inputIndex = decoder.dequeueInputBuffer(CODEC_INPUT_TIMEOUT_US)
            if (inputIndex >= 0) {
                val inputBuf = decoder.getInputBuffer(inputIndex)
                if (inputBuf != null) {
                    inputBuf.clear()
                    val toCopy = packet.payload.size.coerceAtMost(inputBuf.capacity())
                    inputBuf.put(packet.payload, 0, toCopy)
                    decoder.queueInputBuffer(inputIndex, 0, toCopy, packet.ptsUs, 0)
                }
            }

            var timeoutUs = CODEC_OUTPUT_TIMEOUT_US
            while (!released.get() && !muted.get()) {
                val outputIndex = decoder.dequeueOutputBuffer(bufferInfo, timeoutUs)
                timeoutUs = 0L
                when {
                    outputIndex >= 0 -> {
                        val outBuf = decoder.getOutputBuffer(outputIndex)
                        val size = bufferInfo.size
                        if (outBuf != null && size > 0) {
                            outBuf.position(bufferInfo.offset)
                            outBuf.limit(bufferInfo.offset + size)
                            if (pcmScratch.size < size) {
                                pcmScratch = ByteArray(size)
                            }
                            outBuf.get(pcmScratch, 0, size)
                            writePcmLocked(track, pcmScratch, size)
                        }
                        decoder.releaseOutputBuffer(outputIndex, false)
                    }
                    outputIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                        // Output stays PCM16 at configured 48kHz stereo.
                    }
                    else -> break
                }
            }
        } catch (_: Throwable) {
            releaseHardwareLocked()
        }
    }

    private fun writePcmLocked(track: AudioTrack, pcmBytes: ByteArray, size: Int) {
        if (size <= 0 || released.get() || muted.get()) return
        try {
            track.write(pcmBytes, 0, size, AudioTrack.WRITE_BLOCKING)
        } catch (_: Throwable) {
            releaseHardwareLocked()
        }
    }

    private fun releaseHardwareLocked() {
        try {
            opusDecoder?.stop()
        } catch (_: Throwable) {
        }
        try {
            opusDecoder?.release()
        } catch (_: Throwable) {
        }
        opusDecoder = null

        try {
            audioTrack?.pause()
            audioTrack?.flush()
            audioTrack?.stop()
        } catch (_: Throwable) {
        }
        try {
            audioTrack?.release()
        } catch (_: Throwable) {
        }
        audioTrack = null
        activeCodec = 0
        activeSampleRate = 0
        activeChannels = 0
    }

    companion object {
        const val CODEC_OPUS: Int = 1
        const val CODEC_PCM16: Int = 2
        const val DEFAULT_SAMPLE_RATE: Int = 48_000
        const val DEFAULT_CHANNELS: Int = 2
        const val DEFAULT_OPUS_PRE_SKIP_SAMPLES: Int = 312
        const val DEFAULT_OPUS_SEEK_PREROLL_NS: Long = 80_000_000L
        const val OPUS_HEAD_BYTES: Int = 19

        private const val MAX_QUEUE_PACKETS: Int = 16
        private const val CODEC_INPUT_TIMEOUT_US: Long = 5_000L
        private const val CODEC_OUTPUT_TIMEOUT_US: Long = 4_000L

        private val CONTROL_WAKE_PACKET = AudioPacket(
            seq = 0,
            ptsUs = 0L,
            sampleRate = DEFAULT_SAMPLE_RATE,
            channels = DEFAULT_CHANNELS,
            codec = 0,
            payload = ByteArray(0),
            isControlWake = true
        )

        /**
         * Builds an RFC 7845 19-byte `OpusHead` identification header (`csd-0`) for Android `MediaCodec`.
         */
        fun buildOpusHeadCsd0(
            sampleRate: Int = DEFAULT_SAMPLE_RATE,
            channels: Int = DEFAULT_CHANNELS,
            preSkipSamples: Int = DEFAULT_OPUS_PRE_SKIP_SAMPLES,
            outputGain: Int = 0
        ): ByteArray {
            val ch = channels.coerceIn(1, 2)
            val preSkip = preSkipSamples.coerceIn(0, 0xFFFF)
            val buf = ByteBuffer.allocate(OPUS_HEAD_BYTES).order(ByteOrder.LITTLE_ENDIAN)
            buf.put("OpusHead".toByteArray(Charsets.US_ASCII))
            buf.put(1.toByte())
            buf.put(ch.toByte())
            buf.putShort(preSkip.toShort())
            buf.putInt(sampleRate)
            buf.putShort(outputGain.toShort())
            buf.put(0.toByte())
            return buf.array()
        }

        fun buildOpusPreSkipCsd1(preSkipSamples: Int = DEFAULT_OPUS_PRE_SKIP_SAMPLES): ByteArray {
            val delayNs = (preSkipSamples.coerceAtLeast(0).toLong() * 1_000_000_000L) / 48_000L
            return buildLittleEndianLongCsd(delayNs)
        }

        fun buildOpusSeekPrerollCsd2(prerollNs: Long = DEFAULT_OPUS_SEEK_PREROLL_NS): ByteArray =
            buildLittleEndianLongCsd(prerollNs.coerceAtLeast(0L))

        fun buildLittleEndianLongCsd(value: Long): ByteArray =
            ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN).putLong(value).array()

        fun computeLowLatencyBufferSize(minBufferBytes: Int, sampleRate: Int, channels: Int): Int {
            val frameBytes = channels.coerceIn(1, 2) * 2
            val fortyMsBytes = ((sampleRate.coerceAtLeast(8_000) * 40) / 1000) * frameBytes
            val doubledMin = (minBufferBytes.coerceAtLeast(frameBytes)) * 2
            val raw = maxOf(doubledMin, fortyMsBytes)
            val rem = raw % frameBytes
            return if (rem == 0) raw else raw + (frameBytes - rem)
        }
    }
}
