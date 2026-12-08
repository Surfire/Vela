package app.vela.android.audio

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaCodec
import android.media.MediaFormat
import android.media.MediaRecorder
import android.os.Process
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Pure JVM-testable PCM16 chunker + sequence/PTS generator for 20ms 48kHz mono mic frames
 * fed into Android's `MediaCodec("audio/opus")` encoder and streamed over QUIC `0x08`.
 */
internal class VelaMicFrameFramer(
    val sampleRate: Int = DEFAULT_SAMPLE_RATE,
    val channels: Int = DEFAULT_CHANNELS,
    val frameDurationMs: Int = DEFAULT_FRAME_DURATION_MS
) {
    val samplesPerFrame: Int = (sampleRate * frameDurationMs) / 1000
    val bytesPerFrame: Int = samplesPerFrame * channels * 2
    val frameDurationUs: Long = frameDurationMs * 1_000L

    private val residual = ByteArray(bytesPerFrame)
    private var residualLen: Int = 0
    private var nextSeq: Int = 0
    private var nextPtsUs: Long = 0L

    fun reset() {
        residualLen = 0
        nextSeq = 0
        nextPtsUs = 0L
    }

    /**
     * Appends raw PCM16 bytes from `AudioRecord.read(...)` and emits zero or more exact
     * [bytesPerFrame]-sized chunks with monotonic `ptsUs`.
     */
    fun feedPcm(src: ByteArray, length: Int, onFrame: (pcmFrame: ByteArray, ptsUs: Long) -> Unit) {
        if (length <= 0) return
        val limit = length.coerceAtMost(src.size)
        var offset = 0
        while (offset < limit) {
            val needed = bytesPerFrame - residualLen
            val take = (limit - offset).coerceAtMost(needed)
            System.arraycopy(src, offset, residual, residualLen, take)
            residualLen += take
            offset += take
            if (residualLen == bytesPerFrame) {
                val pts = nextPtsUs
                nextPtsUs += frameDurationUs
                residualLen = 0
                onFrame(residual, pts)
            }
        }
    }

    fun nextEncodedSeq(): Int = nextSeq++

    companion object {
        const val DEFAULT_SAMPLE_RATE: Int = 48_000
        const val DEFAULT_CHANNELS: Int = 1
        const val DEFAULT_FRAME_DURATION_MS: Int = 20
        const val DEFAULT_OPUS_BITRATE_BPS: Int = 32_000
        const val MAX_ENCODED_PACKET_BYTES: Int = 64 * 1024
    }
}

/**
 * Opt-in low-latency bidirectional virtual microphone capture (`UniStreamKind::ClientAudioFrame = 0x08`).
 *
 * Zero Hot-Path Tax:
 * - Default OFF; allocates zero `AudioRecord` or `MediaCodec` resources until [start] is invoked.
 * - Captures 48kHz mono PCM16 via `VOICE_COMMUNICATION` (fallback `MIC`), encodes RFC 6716 Opus
 *   frames via Android platform `MediaCodec("audio/opus")`, and streams packets to [onEncodedPacket].
 * - Guaranteed idempotent teardown via [stop].
 */
class VelaMicCapture(
    private val onEncodedPacket: (seq: Int, ptsUs: Long, sampleRate: Int, channels: Int, opusPayload: ByteArray) -> Boolean,
    private val onStateChanged: (active: Boolean, errorMessage: String?) -> Unit = { _, _ -> }
) {
    private val running = AtomicBoolean(false)
    private val lock = Any()
    private var captureThread: Thread? = null

    val isRunning: Boolean
        get() = running.get()

    /**
     * Starts capturing & Opus-encoding microphone audio on a dedicated urgent-audio thread.
     * Caller MUST have verified `Manifest.permission.RECORD_AUDIO` before invoking.
     */
    fun start(): Boolean {
        if (!running.compareAndSet(false, true)) return true
        val thread = Thread({ runCaptureLoop() }, "vela-mic-capture").apply {
            isDaemon = true
        }
        synchronized(lock) {
            captureThread = thread
        }
        thread.start()
        return true
    }

    fun stop() {
        val wasRunning = running.getAndSet(false)
        val thread = synchronized(lock) {
            val t = captureThread
            captureThread = null
            t
        }
        thread?.interrupt()
        if (thread != null && Thread.currentThread() !== thread) {
            try {
                thread.join(350L)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
        }
        if (wasRunning) {
            onStateChanged(false, null)
        }
    }

    @SuppressLint("MissingPermission")
    private fun createAudioRecord(sampleRate: Int): AudioRecord? {
        val minBuf = AudioRecord.getMinBufferSize(
            sampleRate,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT
        )
        if (minBuf <= 0) return null
        val frameBytes = (sampleRate * VelaMicFrameFramer.DEFAULT_FRAME_DURATION_MS / 1000) * 2
        val bufBytes = maxOf(minBuf * 2, frameBytes * 4)

        val sources = intArrayOf(
            MediaRecorder.AudioSource.VOICE_COMMUNICATION,
            MediaRecorder.AudioSource.MIC
        )
        for (source in sources) {
            try {
                val rec = AudioRecord(
                    source,
                    sampleRate,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT,
                    bufBytes
                )
                if (rec.state == AudioRecord.STATE_INITIALIZED) {
                    return rec
                }
                rec.release()
            } catch (_: Throwable) {
            }
        }
        return null
    }

    private fun createOpusEncoder(sampleRate: Int, channels: Int): MediaCodec? {
        var codec: MediaCodec? = null
        return try {
            val format = MediaFormat.createAudioFormat(
                MediaFormat.MIMETYPE_AUDIO_OPUS,
                sampleRate,
                channels
            ).apply {
                setInteger(MediaFormat.KEY_BIT_RATE, VelaMicFrameFramer.DEFAULT_OPUS_BITRATE_BPS)
                setInteger(MediaFormat.KEY_COMPLEXITY, 5)
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 8192)
            }
            codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
            codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            codec.start()
            codec
        } catch (_: Throwable) {
            runCatching { codec?.release() }
            null
        }
    }

    private fun runCaptureLoop() {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        } catch (_: Throwable) {
        }

        val sampleRate = VelaMicFrameFramer.DEFAULT_SAMPLE_RATE
        val channels = VelaMicFrameFramer.DEFAULT_CHANNELS
        val framer = VelaMicFrameFramer(sampleRate = sampleRate, channels = channels)
        var recorder: AudioRecord? = null
        var encoder: MediaCodec? = null
        var errorMsg: String? = null

        try {
            recorder = createAudioRecord(sampleRate)
            if (recorder == null) {
                errorMsg = "无法初始化麦克风录音"
                return
            }
            encoder = createOpusEncoder(sampleRate, channels)
            if (encoder == null) {
                errorMsg = "当前设备不支持 Opus 音频编码"
                return
            }

            recorder.startRecording()
            onStateChanged(true, null)

            val readBuf = ByteArray(framer.bytesPerFrame)
            val bufferInfo = MediaCodec.BufferInfo()
            while (running.get() && !Thread.currentThread().isInterrupted) {
                val read = recorder.read(readBuf, 0, readBuf.size)
                if (read <= 0) {
                    if (read < 0) break
                    continue
                }
                framer.feedPcm(readBuf, read) { frameBytes, ptsUs ->
                    if (!running.get()) return@feedPcm
                    encodeAndDrain(encoder, framer, frameBytes, ptsUs, sampleRate, channels, bufferInfo)
                }
            }
        } catch (_: Throwable) {
            if (running.get()) {
                errorMsg = "麦克风采集已中断"
            }
        } finally {
            running.set(false)
            synchronized(lock) {
                if (captureThread === Thread.currentThread()) {
                    captureThread = null
                }
            }
            try {
                recorder?.stop()
            } catch (_: Throwable) {
            }
            try {
                recorder?.release()
            } catch (_: Throwable) {
            }
            try {
                encoder?.stop()
            } catch (_: Throwable) {
            }
            try {
                encoder?.release()
            } catch (_: Throwable) {
            }
            onStateChanged(false, errorMsg)
        }
    }

    private fun encodeAndDrain(
        encoder: MediaCodec,
        framer: VelaMicFrameFramer,
        frameBytes: ByteArray,
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        bufferInfo: MediaCodec.BufferInfo
    ) {
        val inIndex = encoder.dequeueInputBuffer(CODEC_INPUT_TIMEOUT_US)
        if (inIndex >= 0) {
            val inBuf = encoder.getInputBuffer(inIndex)
            if (inBuf != null) {
                inBuf.clear()
                val toCopy = frameBytes.size.coerceAtMost(inBuf.capacity())
                inBuf.put(frameBytes, 0, toCopy)
                encoder.queueInputBuffer(inIndex, 0, toCopy, ptsUs, 0)
            }
        }

        var outTimeout = CODEC_OUTPUT_TIMEOUT_US
        while (running.get()) {
            val outIndex = encoder.dequeueOutputBuffer(bufferInfo, outTimeout)
            outTimeout = 0L
            when {
                outIndex >= 0 -> {
                    val isConfig = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                    val size = bufferInfo.size
                    if (!isConfig && size in 1..VelaMicFrameFramer.MAX_ENCODED_PACKET_BYTES) {
                        val outBuf = encoder.getOutputBuffer(outIndex)
                        if (outBuf != null) {
                            outBuf.position(bufferInfo.offset)
                            outBuf.limit(bufferInfo.offset + size)
                            val payload = ByteArray(size)
                            outBuf.get(payload)
                            val seq = framer.nextEncodedSeq()
                            onEncodedPacket(seq, bufferInfo.presentationTimeUs.coerceAtLeast(0L), sampleRate, channels, payload)
                        }
                    }
                    encoder.releaseOutputBuffer(outIndex, false)
                }
                outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    // Continue draining encoded Opus packets.
                }
                else -> break
            }
        }
    }

    companion object {
        private const val CODEC_INPUT_TIMEOUT_US: Long = 5_000L
        private const val CODEC_OUTPUT_TIMEOUT_US: Long = 2_000L
    }
}
