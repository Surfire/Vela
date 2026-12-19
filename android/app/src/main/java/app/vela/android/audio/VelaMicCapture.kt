package app.vela.android.audio

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaCodec
import android.media.MediaFormat
import android.media.MediaRecorder
import android.media.audiofx.AcousticEchoCanceler
import android.os.Process
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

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
 * Internal audio capture & Opus encode seam so pure JVM concurrency tests can verify
 * non-blocking `stop()`, `read < 0` dead-mic error reporting, generation-fenced callbacks,
 * and sustained send-backpressure teardown without Android HAL dependencies.
 */
internal interface MicAudioInput {
    fun startRecording()
    fun read(buffer: ByteArray, offset: Int, size: Int): Int
    fun stop()
    fun release()
}

internal interface MicOpusEncoder {
    fun encodeAndDrain(
        pcmFrame: ByteArray,
        ptsUs: Long,
        onEncoded: (encodedPtsUs: Long, opusPayload: ByteArray) -> Unit
    )
    fun release()
}

internal interface MicCaptureBackend {
    fun createAudioInput(sampleRate: Int): MicAudioInput?
    fun createOpusEncoder(sampleRate: Int, channels: Int): MicOpusEncoder?
}

internal object AndroidMicCaptureBackend : MicCaptureBackend {
    @SuppressLint("MissingPermission")
    override fun createAudioInput(sampleRate: Int): MicAudioInput? {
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
                    val aec = try {
                        if (AcousticEchoCanceler.isAvailable()) {
                            AcousticEchoCanceler.create(rec.audioSessionId)?.apply {
                                enabled = true
                            }
                        } else {
                            null
                        }
                    } catch (_: Throwable) {
                        null
                    }
                    val started = AtomicBoolean(false)
                    val stopped = AtomicBoolean(false)
                    val released = AtomicBoolean(false)
                    return object : MicAudioInput {
                        override fun startRecording() {
                            if (released.get() || stopped.get()) return
                            if (started.compareAndSet(false, true)) {
                                rec.startRecording()
                            }
                        }
                        override fun read(buffer: ByteArray, offset: Int, size: Int): Int =
                            rec.read(buffer, offset, size)
                        override fun stop() {
                            if (stopped.compareAndSet(false, true) && started.get()) {
                                try {
                                    rec.stop()
                                } catch (_: Throwable) {
                                }
                            }
                        }
                        override fun release() {
                            if (!released.compareAndSet(false, true)) return
                            if (stopped.compareAndSet(false, true) && started.get()) {
                                try {
                                    rec.stop()
                                } catch (_: Throwable) {
                                }
                            }
                            try {
                                aec?.release()
                            } catch (_: Throwable) {
                            }
                            try {
                                rec.release()
                            } catch (_: Throwable) {
                            }
                        }
                    }
                }
                rec.release()
            } catch (_: Throwable) {
            }
        }
        return null
    }

    override fun createOpusEncoder(sampleRate: Int, channels: Int): MicOpusEncoder? {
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
            val activeCodec = codec
            val bufferInfo = MediaCodec.BufferInfo()
            object : MicOpusEncoder {
                override fun encodeAndDrain(
                    pcmFrame: ByteArray,
                    ptsUs: Long,
                    onEncoded: (encodedPtsUs: Long, opusPayload: ByteArray) -> Unit
                ) {
                    val inIndex = activeCodec.dequeueInputBuffer(CODEC_INPUT_TIMEOUT_US)
                    if (inIndex >= 0) {
                        val inBuf = activeCodec.getInputBuffer(inIndex)
                        if (inBuf != null) {
                            inBuf.clear()
                            val toCopy = pcmFrame.size.coerceAtMost(inBuf.capacity())
                            inBuf.put(pcmFrame, 0, toCopy)
                            activeCodec.queueInputBuffer(inIndex, 0, toCopy, ptsUs, 0)
                        }
                    }

                    var outTimeout = CODEC_OUTPUT_TIMEOUT_US
                    while (true) {
                        val outIndex = activeCodec.dequeueOutputBuffer(bufferInfo, outTimeout)
                        outTimeout = 0L
                        when {
                            outIndex >= 0 -> {
                                val isConfig = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                                val size = bufferInfo.size
                                if (!isConfig && size in 1..VelaMicFrameFramer.MAX_ENCODED_PACKET_BYTES) {
                                    val outBuf = activeCodec.getOutputBuffer(outIndex)
                                    if (outBuf != null) {
                                        outBuf.position(bufferInfo.offset)
                                        outBuf.limit(bufferInfo.offset + size)
                                        val payload = ByteArray(size)
                                        outBuf.get(payload)
                                        onEncoded(bufferInfo.presentationTimeUs.coerceAtLeast(0L), payload)
                                    }
                                }
                                activeCodec.releaseOutputBuffer(outIndex, false)
                            }
                            outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                                // Continue draining encoded Opus packets.
                            }
                            else -> break
                        }
                    }
                }

                override fun release() {
                    try {
                        activeCodec.stop()
                    } catch (_: Throwable) {
                    }
                    try {
                        activeCodec.release()
                    } catch (_: Throwable) {
                    }
                }
            }
        } catch (_: Throwable) {
            runCatching { codec?.release() }
            null
        }
    }

    private const val CODEC_INPUT_TIMEOUT_US: Long = 5_000L
    private const val CODEC_OUTPUT_TIMEOUT_US: Long = 2_000L
}

/**
 * Idempotent lifecycle wrapper guaranteeing `delegate.stop()` and `delegate.release()` each
 * execute at most ONCE across concurrent UI teardown (`VelaMicCapture.stop()`) and worker `finally`.
 */
internal class IdempotentMicAudioInput(
    private val delegate: MicAudioInput
) : MicAudioInput {
    private val state = AtomicInteger(STATE_INIT)

    override fun startRecording() {
        if (state.compareAndSet(STATE_INIT, STATE_RECORDING)) {
            delegate.startRecording()
        }
    }

    override fun read(buffer: ByteArray, offset: Int, size: Int): Int =
        delegate.read(buffer, offset, size)

    override fun stop() {
        while (true) {
            when (val cur = state.get()) {
                STATE_RECORDING -> {
                    if (state.compareAndSet(STATE_RECORDING, STATE_STOPPED)) {
                        delegate.stop()
                        return
                    }
                }
                STATE_INIT -> {
                    if (state.compareAndSet(STATE_INIT, STATE_STOPPED)) {
                        return
                    }
                }
                else -> return
            }
        }
    }

    override fun release() {
        val prev = state.getAndSet(STATE_RELEASED)
        if (prev == STATE_RELEASED) return
        if (prev == STATE_RECORDING) {
            try {
                delegate.stop()
            } catch (_: Throwable) {
            }
        }
        delegate.release()
    }

    private companion object {
        const val STATE_INIT = 0
        const val STATE_RECORDING = 1
        const val STATE_STOPPED = 2
        const val STATE_RELEASED = 3
    }
}

/**
 * Opt-in low-latency bidirectional virtual microphone capture (`UniStreamKind::ClientAudioFrame = 0x08`).
 *
 * Zero Hot-Path Tax:
 * - Default OFF; allocates zero `AudioRecord`, `AcousticEchoCanceler`, or `MediaCodec` resources until [start].
 * - Captures 48kHz mono PCM16 via `VOICE_COMMUNICATION` (fallback `MIC`) with `AcousticEchoCanceler`
 *   attached on `recorder.audioSessionId` when available (keeping playback `USAGE_MEDIA` untouched).
 * - Non-blocking [stop] unblocks `AudioRecord.read()` off the UI thread (zero 350ms UI `join`).
 * - Monotonic capture-instance generation prevents stale `onStateChanged(true)` after stop/host switch.
 */
class VelaMicCapture internal constructor(
    private val onEncodedPacket: (seq: Int, ptsUs: Long, sampleRate: Int, channels: Int, opusPayload: ByteArray) -> Boolean,
    private val onStateChanged: (active: Boolean, errorMessage: String?) -> Unit = { _, _ -> },
    private val backend: MicCaptureBackend = AndroidMicCaptureBackend,
    private val stopExecutor: Executor = defaultStopExecutor,
    private val maxConsecutiveSendFailures: Int = DEFAULT_MAX_CONSECUTIVE_SEND_FAILURES
) {
    constructor(
        onEncodedPacket: (seq: Int, ptsUs: Long, sampleRate: Int, channels: Int, opusPayload: ByteArray) -> Boolean,
        onStateChanged: (active: Boolean, errorMessage: String?) -> Unit = { _, _ -> }
    ) : this(
        onEncodedPacket = onEncodedPacket,
        onStateChanged = onStateChanged,
        backend = AndroidMicCaptureBackend,
        stopExecutor = defaultStopExecutor,
        maxConsecutiveSendFailures = DEFAULT_MAX_CONSECUTIVE_SEND_FAILURES
    )

    private val running = AtomicBoolean(false)
    private val captureGeneration = AtomicLong(0L)
    private val lock = Any()
    private var captureThread: Thread? = null
    @Volatile
    private var activeRecorder: MicAudioInput? = null
    @Volatile
    private var activeTerminalEmitted: AtomicBoolean? = null

    val isRunning: Boolean
        get() = running.get()

    /**
     * Starts capturing & Opus-encoding microphone audio on a dedicated urgent-audio thread.
     * Caller MUST have verified `Manifest.permission.RECORD_AUDIO` before invoking.
     */
    fun start(): Boolean {
        if (!running.compareAndSet(false, true)) return true
        val gen = captureGeneration.incrementAndGet()
        val terminalEmitted = AtomicBoolean(false)
        val thread = Thread({ runCaptureLoop(gen, terminalEmitted) }, "vela-mic-capture").apply {
            isDaemon = true
        }
        synchronized(lock) {
            captureThread = thread
            activeTerminalEmitted = terminalEmitted
        }
        thread.start()
        return true
    }

    /**
     * Non-blocking idempotent teardown safe to invoke directly on the Android UI thread:
     * invalidates the capture generation immediately and unblocks `AudioRecord.read()` off-thread
     * without calling `thread.join(...)` on the caller thread.
     */
    fun stop() {
        val wasRunning = running.getAndSet(false)
        captureGeneration.incrementAndGet()
        val thread: Thread?
        val recorder: MicAudioInput?
        val terminalEmitted: AtomicBoolean?
        synchronized(lock) {
            thread = captureThread
            captureThread = null
            recorder = activeRecorder
            activeRecorder = null
            terminalEmitted = activeTerminalEmitted
            activeTerminalEmitted = null
        }
        thread?.interrupt()
        if (recorder != null) {
            stopExecutor.execute {
                try {
                    recorder.stop()
                } catch (_: Throwable) {
                }
            }
        }
        if (wasRunning && (terminalEmitted == null || terminalEmitted.compareAndSet(false, true))) {
            onStateChanged(false, null)
        }
    }

    private fun runCaptureLoop(myGeneration: Long, terminalEmitted: AtomicBoolean) {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        } catch (_: Throwable) {
        }

        val sampleRate = VelaMicFrameFramer.DEFAULT_SAMPLE_RATE
        val channels = VelaMicFrameFramer.DEFAULT_CHANNELS
        val framer = VelaMicFrameFramer(sampleRate = sampleRate, channels = channels)
        var recorder: MicAudioInput? = null
        var encoder: MicOpusEncoder? = null
        var errorMsg: String? = null
        var consecutiveSendFailures = 0

        try {
            if (!isGenerationActive(myGeneration)) return
            val rawRecorder = backend.createAudioInput(sampleRate)
            if (rawRecorder == null) {
                errorMsg = "无法初始化麦克风录音"
                return
            }
            recorder = IdempotentMicAudioInput(rawRecorder)
            synchronized(lock) {
                if (!isGenerationActive(myGeneration)) {
                    return
                }
                activeRecorder = recorder
            }
            encoder = backend.createOpusEncoder(sampleRate, channels)
            if (encoder == null) {
                errorMsg = "当前设备不支持 Opus 音频编码"
                return
            }

            if (!isGenerationActive(myGeneration)) return
            recorder.startRecording()
            if (!isGenerationActive(myGeneration)) return
            onStateChanged(true, null)

            val readBuf = ByteArray(framer.bytesPerFrame)
            while (isGenerationActive(myGeneration) && !Thread.currentThread().isInterrupted) {
                val read = recorder.read(readBuf, 0, readBuf.size)
                if (read <= 0) {
                    if (read < 0) {
                        if (isGenerationActive(myGeneration)) {
                            errorMsg = "麦克风设备已断开或不可用"
                        }
                        break
                    }
                    continue
                }
                framer.feedPcm(readBuf, read) { frameBytes, ptsUs ->
                    if (!isGenerationActive(myGeneration)) return@feedPcm
                    encoder.encodeAndDrain(frameBytes, ptsUs) { encodedPtsUs, payload ->
                        if (!isGenerationActive(myGeneration)) return@encodeAndDrain
                        val seq = framer.nextEncodedSeq()
                        val sent = onEncodedPacket(seq, encodedPtsUs, sampleRate, channels, payload)
                        if (sent) {
                            consecutiveSendFailures = 0
                        } else {
                            consecutiveSendFailures += 1
                            if (consecutiveSendFailures >= maxConsecutiveSendFailures.coerceAtLeast(1)) {
                                if (isGenerationActive(myGeneration)) {
                                    errorMsg = "麦克风传输受阻，已自动停止"
                                }
                                running.set(false)
                            }
                        }
                    }
                }
            }
        } catch (_: Throwable) {
            if (isGenerationActive(myGeneration)) {
                errorMsg = "麦克风采集已中断"
            }
        } finally {
            if (captureGeneration.get() == myGeneration) {
                running.set(false)
            }
            synchronized(lock) {
                if (captureThread === Thread.currentThread()) {
                    captureThread = null
                }
                if (activeRecorder === recorder) {
                    activeRecorder = null
                }
                if (activeTerminalEmitted === terminalEmitted) {
                    activeTerminalEmitted = null
                }
            }
            try {
                recorder?.release()
            } catch (_: Throwable) {
            }
            try {
                encoder?.release()
            } catch (_: Throwable) {
            }
            if (terminalEmitted.compareAndSet(false, true)) {
                onStateChanged(false, errorMsg)
            }
        }
    }

    private fun isGenerationActive(myGeneration: Long): Boolean =
        running.get() && captureGeneration.get() == myGeneration

    companion object {
        internal const val DEFAULT_MAX_CONSECUTIVE_SEND_FAILURES: Int = 25

        private val defaultStopExecutor: Executor = Executors.newSingleThreadExecutor { r ->
            Thread(r, "vela-mic-stop").apply { isDaemon = true }
        }
    }
}
