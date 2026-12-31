package app.vela.android.audio

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioRouting
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.media.PlaybackParams
import android.os.Build
import android.os.Process
import android.os.SystemClock
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.TreeMap
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import kotlin.math.abs
import kotlin.math.pow
import kotlin.math.roundToInt

/**
 * Clean PCM16 audio output sink boundary decoupling decode/jitter scheduling from the platform
 * audio backend (Android `AudioTrack` today; ready for Wave 3 native AAudio / Oboe drop-in).
 */
internal interface AudioPcmSink {
    fun configure(sampleRate: Int, channels: Int): Boolean
    fun ensurePlaying(): Boolean
    fun writePcm(pcmBytes: ByteArray, size: Int): Boolean
    fun supportsNativeOpus(): Boolean = false
    fun writeOpus(opusBytes: ByteArray?): Boolean = false
    fun currentNativeHandle(): Long = 0L
    fun getNativeTelemetry(): LongArray? = null
    fun setNativeHandleChangedListener(listener: ((Long) -> Unit)?) {}
    fun setDirectMuted(muted: Boolean) {}
    fun setPlaybackSpeed(rate: Float) {}
    fun drainAndStop() {}
    fun pauseAndFlush()
    fun release()
}

/**
 * Default Android `AudioTrack` low-latency sink (`PERFORMANCE_MODE_LOW_LATENCY`, `USAGE_MEDIA`).
 *
 * Thread-safety & latency invariants:
 * - Lifecycle state (`audioTrack`, speed, routing listener, buffer size) is guarded by `trackLock`.
 * - `writePcm()` executes blocking `AudioTrack.write(...)` OUTSIDE `trackLock` so `pauseAndFlush()`
 *   can unblock a stalled write immediately without deadlocking.
 * - Sets an explicit low `startThresholdInFrames` (~40ms, API 31+) so short Live speech utterances
 *   play immediately instead of stalling behind a 640ms+ Bluetooth A2DP default start threshold.
 * - Watches `AudioRouting.OnRoutingChangedListener` so BT A2DP <-> Speaker route switches shrink or
 *   grow the `AudioTrack` buffer cleanly on the next write instead of pinning a huge A2DP buffer.
 */
internal class AudioTrackPcmSink(
    private val applySpeedToTrack: (AudioTrack, Float) -> Unit = VelaAudioPlayer::applyAndroidPlaybackSpeed
) : AudioPcmSink {
    private val trackLock = Any()
    @Volatile
    private var audioTrack: AudioTrack? = null
    @Volatile
    private var playbackSpeed: Float = VelaAudioPlayer.DEFAULT_PLAYBACK_SPEED
    private var appliedPlaybackSpeed: Float = VelaAudioPlayer.DEFAULT_PLAYBACK_SPEED
    private var configuredRate: Int = 0
    private var configuredChannels: Int = 0
    private var configuredBufferBytes: Int = 0
    private var routedDeviceId: Int = -1
    private var routingListener: AudioRouting.OnRoutingChangedListener? = null
    @Volatile
    private var reconfigureRequested: Boolean = false

    override fun configure(sampleRate: Int, channels: Int): Boolean {
        synchronized(trackLock) {
            if (audioTrack != null &&
                configuredRate == sampleRate &&
                configuredChannels == channels &&
                !reconfigureRequested
            ) {
                applyPendingSpeedLocked()
                return true
            }
        }
        release()
        return configureFresh(sampleRate, channels)
    }

    private fun configureFresh(sampleRate: Int, channels: Int): Boolean {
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

            val bufferBytes = VelaAudioPlayer.computeLowLatencyBufferSize(minBuf, sampleRate, channels)
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(VelaAudioPlayer.resolveAudioContentType(sampleRate, channels))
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
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                try {
                    val threshold = VelaAudioPlayer.computeStartThresholdFrames(
                        bufferSizeInFrames = track.bufferSizeInFrames,
                        sampleRate = sampleRate
                    )
                    track.setStartThresholdInFrames(threshold)
                } catch (_: Throwable) {
                }
            }
            track.play()
            val speed = playbackSpeed
            val appliedSpeed = if (abs(speed - VelaAudioPlayer.DEFAULT_PLAYBACK_SPEED) >= 0.01f) {
                applySpeedToTrack(track, speed)
                speed
            } else {
                VelaAudioPlayer.DEFAULT_PLAYBACK_SPEED
            }
            val initialDeviceId = try {
                track.routedDevice?.id ?: -1
            } catch (_: Throwable) {
                -1
            }
            val listener = AudioRouting.OnRoutingChangedListener { routing ->
                val newDevId = try {
                    routing.routedDevice?.id ?: -1
                } catch (_: Throwable) {
                    -1
                }
                if (newDevId <= 0) return@OnRoutingChangedListener
                synchronized(trackLock) {
                    if (audioTrack !== track) return@synchronized
                    val prevDevId = routedDeviceId
                    routedDeviceId = newDevId
                    if (prevDevId > 0 && prevDevId != newDevId) {
                        val sr = configuredRate
                        val ch = configuredChannels
                        if (sr > 0 && ch > 0) {
                            val chMask = if (ch == 1) {
                                AudioFormat.CHANNEL_OUT_MONO
                            } else {
                                AudioFormat.CHANNEL_OUT_STEREO
                            }
                            val freshMin = AudioTrack.getMinBufferSize(
                                sr,
                                chMask,
                                AudioFormat.ENCODING_PCM_16BIT
                            )
                            if (freshMin > 0) {
                                val freshBuf = VelaAudioPlayer.computeLowLatencyBufferSize(freshMin, sr, ch)
                                if (VelaAudioPlayer.shouldReconfigureForRouteBuffer(configuredBufferBytes, freshBuf)) {
                                    reconfigureRequested = true
                                }
                            }
                        }
                    }
                }
            }
            val attachedListener = try {
                track.addOnRoutingChangedListener(listener, null)
                listener
            } catch (_: Throwable) {
                null
            }
            synchronized(trackLock) {
                audioTrack = track
                configuredRate = sampleRate
                configuredChannels = channels
                configuredBufferBytes = bufferBytes
                appliedPlaybackSpeed = appliedSpeed
                routedDeviceId = initialDeviceId
                routingListener = attachedListener
                reconfigureRequested = false
            }
            true
        } catch (_: Throwable) {
            release()
            false
        }
    }

    private fun applyPendingSpeedLocked() {
        val track = audioTrack ?: return
        val target = playbackSpeed
        if (abs(target - appliedPlaybackSpeed) < 0.01f) return
        applySpeedToTrack(track, target)
        appliedPlaybackSpeed = target
    }

    private fun reconfigureIfNeeded(): Boolean {
        if (!reconfigureRequested) return true
        val (sr, ch) = synchronized(trackLock) {
            if (!reconfigureRequested) return true
            val rate = configuredRate
            val channels = configuredChannels
            reconfigureRequested = false
            rate to channels
        }
        if (sr <= 0 || ch <= 0) return false
        release()
        return configureFresh(sr, ch)
    }

    override fun setPlaybackSpeed(rate: Float) {
        val clamped = VelaAudioPlayer.sanitizePlaybackSpeed(rate)
        synchronized(trackLock) {
            playbackSpeed = clamped
            applyPendingSpeedLocked()
        }
    }

    override fun ensurePlaying(): Boolean {
        if (!reconfigureIfNeeded()) return false
        val track = synchronized(trackLock) {
            applyPendingSpeedLocked()
            audioTrack
        } ?: return false
        if (track.playState == AudioTrack.PLAYSTATE_PLAYING) return true
        return try {
            track.play()
            true
        } catch (_: Throwable) {
            release()
            false
        }
    }

    override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
        if (size <= 0) return true
        if (!reconfigureIfNeeded()) return false
        val track = synchronized(trackLock) {
            applyPendingSpeedLocked()
            audioTrack
        } ?: return false
        return try {
            track.write(pcmBytes, 0, size, AudioTrack.WRITE_BLOCKING) >= 0
        } catch (_: Throwable) {
            release()
            false
        }
    }

    override fun drainAndStop() {
        val track = synchronized(trackLock) { audioTrack } ?: return
        try {
            if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                // In MODE_STREAM, stop() plays out any remaining buffered frames cleanly before stopping,
                // preventing 1s AudioFlinger starvation underruns (`restartIfDisabled`) between turns.
                track.stop()
            }
        } catch (_: Throwable) {
        }
    }

    override fun pauseAndFlush() {
        val track = synchronized(trackLock) { audioTrack } ?: return
        try {
            if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                track.pause()
                track.flush()
            }
        } catch (_: Throwable) {
        }
    }

    override fun release() {
        val (track, listener) = synchronized(trackLock) {
            val prevTrack = audioTrack
            val prevListener = routingListener
            audioTrack = null
            routingListener = null
            configuredRate = 0
            configuredChannels = 0
            configuredBufferBytes = 0
            routedDeviceId = -1
            appliedPlaybackSpeed = VelaAudioPlayer.DEFAULT_PLAYBACK_SPEED
            reconfigureRequested = false
            prevTrack to prevListener
        }
        if (track != null) {
            if (listener != null) {
                try {
                    track.removeOnRoutingChangedListener(listener)
                } catch (_: Throwable) {
                }
            }
            try {
                if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
                    track.pause()
                    track.flush()
                }
                if (track.playState != AudioTrack.PLAYSTATE_STOPPED) {
                    track.stop()
                }
            } catch (_: Throwable) {
            }
            try {
                track.release()
            } catch (_: Throwable) {
            }
        }
    }
}

internal data class AudioPacket(
    val seq: Int,
    val ptsUs: Long,
    val sampleRate: Int,
    val channels: Int,
    val codec: Int,
    val payload: ByteArray,
    val arrivalMs: Long = 0L,
    val durationMs: Int = DEFAULT_FRAME_DURATION_MS,
    val streamGen: Long = 0L
) {
    companion object {
        const val DEFAULT_FRAME_DURATION_MS: Int = 20
    }
}

internal sealed class AudioPlayoutStep {
    data class Play(val packet: AudioPacket) : AudioPlayoutStep()
    data class Conceal(
        val missingSeq: Int,
        val sampleRate: Int,
        val channels: Int,
        val durationMs: Int
    ) : AudioPlayoutStep()

    data class Wait(val waitMs: Long) : AudioPlayoutStep()
}

/**
 * Pure JVM-testable adaptive jitter buffer (25-60ms playout target on the Kotlin fallback /
 * variable-speed / Live speech path; completely bypassed when direct pure-Rust AAudio is attached)
 * engineered for 20ms audio frames over reliable QUIC uni-streams:
 * - Wrap-safe 32-bit sequence reordering
 * - RFC 3550 EWMA inter-arrival jitter tracking clamped cleanly to [minTargetDelayMs, maxTargetDelayMs]
 * - NEVER falsely advances `nextExpectedSeq` or conceals when the queue is simply empty awaiting
 *   the next scheduled 20ms packet (the hardware AAudio/AudioTrack ring absorbs normal Wi-Fi jitter!)
 * - Only invokes bounded PLC (`AudioPlayoutStep.Conceal`) when a true sequence gap is proven by
 *   newer packets arriving ahead of a missing sequence past `gapAllowMs`
 * - Overflow head-trimming so latency never drifts unboundedly on bursts
 */
internal class AudioJitterBuffer(
    private val minTargetDelayMs: Int = MIN_TARGET_DELAY_MS,
    private val maxTargetDelayMs: Int = MAX_TARGET_DELAY_MS,
    private val maxPackets: Int = MAX_BUFFERED_PACKETS
) {
    companion object {
        const val MIN_TARGET_DELAY_MS: Int = 12
        const val MAX_TARGET_DELAY_MS: Int = 35
        const val DEFAULT_TARGET_DELAY_MS: Int = 15
        const val MAX_BUFFERED_PACKETS: Int = 5
        const val CATCHUP_TRIM_MARGIN_MS: Int = 40
        /** Speech-safe queue ceiling (~10s of 40ms 24kHz mono Live TTS frames) so mid-sentence chunks never drop. */
        const val MAX_SPEECH_BUFFERED_PACKETS: Int = 250
        const val MAX_CONSECUTIVE_CONCEALS: Int = 4
        const val IDLE_REPRIME_TIMEOUT_MS: Long = 300L
        const val BACKWARD_PTS_RESET_THRESHOLD_US: Long = 80_000L

        /** Wrap-safe signed 32-bit sequence comparator: negative if `a` precedes `b`. */
        fun seqDiff(a: Int, b: Int): Int = a - b
    }

    private val packets = TreeMap<Int, AudioPacket> { a, b -> seqDiff(a, b) }
    private var initialized: Boolean = false
    private var primed: Boolean = false
    private var nextExpectedSeq: Int = 0
    private var lastSampleRate: Int = VelaAudioPlayer.DEFAULT_SAMPLE_RATE
    private var lastChannels: Int = VelaAudioPlayer.DEFAULT_CHANNELS
    private var lastDurationMs: Int = AudioPacket.DEFAULT_FRAME_DURATION_MS
    private var firstBufferedAtMs: Long = 0L
    private var emptySinceMs: Long = 0L
    private var gapStartedAtMs: Long = 0L
    private var consecutiveConceals: Int = 0

    // EWMA inter-arrival jitter & stream-restart discontinuity tracking
    private var hasLastTiming: Boolean = false
    private var lastArrivalMs: Long = 0L
    private var lastPtsUs: Long = 0L
    private var lastOfferedSeq: Int = 0
    private var hasLastPlayedPts: Boolean = false
    private var lastPlayedPtsUs: Long = 0L
    private var pendingRestartActive: Boolean = false
    private var pendingRestartSeq: Int = 0
    private var pendingRestartPtsUs: Long = 0L
    private var ewmaJitterMs: Float = 0f
    private var passThroughMode: Boolean = false

    var targetDelayMs: Int = DEFAULT_TARGET_DELAY_MS.coerceIn(minTargetDelayMs, maxTargetDelayMs)
        private set

    val isPassThroughMode: Boolean
        get() = passThroughMode

    val size: Int
        get() = packets.size

    fun setPassThroughMode(enabled: Boolean) {
        if (passThroughMode == enabled) return
        passThroughMode = enabled
        targetDelayMs = if (enabled) {
            0
        } else {
            DEFAULT_TARGET_DELAY_MS.coerceIn(minTargetDelayMs, maxTargetDelayMs)
        }
    }

    fun reset() {
        packets.clear()
        initialized = false
        primed = false
        nextExpectedSeq = 0
        firstBufferedAtMs = 0L
        emptySinceMs = 0L
        gapStartedAtMs = 0L
        consecutiveConceals = 0
        hasLastTiming = false
        lastArrivalMs = 0L
        lastPtsUs = 0L
        lastOfferedSeq = 0
        hasLastPlayedPts = false
        lastPlayedPtsUs = 0L
        pendingRestartActive = false
        pendingRestartSeq = 0
        pendingRestartPtsUs = 0L
        ewmaJitterMs = 0f
        targetDelayMs = if (passThroughMode) {
            0
        } else {
            DEFAULT_TARGET_DELAY_MS.coerceIn(minTargetDelayMs, maxTargetDelayMs)
        }
    }

    fun offer(packet: AudioPacket, nowMs: Long) {
        val normalizedDuration = estimateDurationMs(packet)
        val stamped = if (packet.arrivalMs > 0L && packet.durationMs == normalizedDuration) {
            packet
        } else {
            packet.copy(arrivalMs = nowMs, durationMs = normalizedDuration)
        }

        if (!initialized) {
            initialized = true
            nextExpectedSeq = stamped.seq
            firstBufferedAtMs = nowMs
            pendingRestartActive = false
        } else if (seqDiff(stamped.seq, nextExpectedSeq) < 0) {
            val isLargeSeqJump = seqDiff(nextExpectedSeq, stamped.seq) > maxPackets * 4
            val refPtsUs = when {
                hasLastPlayedPts -> lastPlayedPtsUs
                hasLastTiming -> lastPtsUs
                else -> Long.MIN_VALUE
            }
            val isBackwardPtsDiscontinuity = refPtsUs != Long.MIN_VALUE &&
                stamped.ptsUs < refPtsUs &&
                ((refPtsUs - stamped.ptsUs) > BACKWARD_PTS_RESET_THRESHOLD_US ||
                    (stamped.ptsUs == 0L && refPtsUs > 0L))
            val isConsecutiveRestart = pendingRestartActive &&
                stamped.seq == pendingRestartSeq + 1 &&
                stamped.ptsUs >= pendingRestartPtsUs

            if (!primed) {
                if (isLargeSeqJump || isBackwardPtsDiscontinuity) {
                    packets.clear()
                    hasLastTiming = false
                    hasLastPlayedPts = false
                    lastPlayedPtsUs = 0L
                    firstBufferedAtMs = nowMs
                }
                nextExpectedSeq = stamped.seq
                pendingRestartActive = false
            } else if (isLargeSeqJump || isBackwardPtsDiscontinuity || isConsecutiveRestart) {
                // Re-sync immediately on remote stream restart (e.g. WASAPI reopen or host switch)
                // even when seqDiff <= maxPackets * 4 (96).
                packets.clear()
                primed = false
                nextExpectedSeq = stamped.seq
                firstBufferedAtMs = nowMs
                emptySinceMs = 0L
                gapStartedAtMs = 0L
                consecutiveConceals = 0
                hasLastTiming = false
                hasLastPlayedPts = false
                lastPlayedPtsUs = 0L
                pendingRestartActive = false
            } else {
                pendingRestartActive = true
                pendingRestartSeq = stamped.seq
                pendingRestartPtsUs = stamped.ptsUs
                return
            }
        } else {
            pendingRestartActive = false
        }

        updateAdaptiveTargetDelay(stamped, nowMs)

        lastSampleRate = stamped.sampleRate
        lastChannels = stamped.channels
        lastDurationMs = stamped.durationMs

        if (packets.isEmpty() && !primed) {
            firstBufferedAtMs = nowMs
        }
        packets[stamped.seq] = stamped

        // Trim oldest packets if burst exceeds bounded ceiling (tight 5-pkt lip-sync ceiling for
        // 48kHz stereo desktop audio; spacious 250-pkt speech ceiling for 24kHz mono Live TTS).
        val effectiveMaxPackets = if (VelaAudioPlayer.isLiveSpeechFormat(stamped.sampleRate, stamped.channels)) {
            maxOf(maxPackets, MAX_SPEECH_BUFFERED_PACKETS)
        } else {
            maxPackets
        }
        while (packets.size > effectiveMaxPackets) {
            val oldest = packets.pollFirstEntry()?.value ?: break
            if (seqDiff(oldest.seq, nextExpectedSeq) >= 0) {
                nextExpectedSeq = oldest.seq + 1
            }
        }
        trimExcessDesktopLatencyIfNeeded(stamped.sampleRate, stamped.channels)
    }

    fun pollNext(nowMs: Long, forceDrain: Boolean = false): AudioPlayoutStep {
        if (packets.isEmpty()) {
            if (!primed) {
                return AudioPlayoutStep.Wait(100L)
            }
            // Do NOT advance `nextExpectedSeq` or emit synthetic PLC merely because the queue
            // emptied between 20ms QUIC packets — the hardware sink (AAudio ring / AudioTrack)
            // already holds our 40-80ms cushion! Wait patiently for the next packet, and only
            // re-prime after a genuine >300ms silence/stall pause.
            if (emptySinceMs == 0L) {
                emptySinceMs = nowMs
                return AudioPlayoutStep.Wait(40L)
            }
            val idleMs = (nowMs - emptySinceMs).coerceAtLeast(0L)
            if (idleMs < IDLE_REPRIME_TIMEOUT_MS) {
                return AudioPlayoutStep.Wait((IDLE_REPRIME_TIMEOUT_MS - idleMs).coerceIn(10L, 40L))
            }
            primed = false
            emptySinceMs = 0L
            gapStartedAtMs = 0L
            consecutiveConceals = 0
            return AudioPlayoutStep.Wait(100L)
        }
        emptySinceMs = 0L

        if (!primed) {
            val bufferedMs = bufferedDurationMs()
            val waitedMs = (nowMs - firstBufferedAtMs).coerceAtLeast(0L)
            if (!forceDrain && !passThroughMode && bufferedMs < targetDelayMs && waitedMs < targetDelayMs) {
                return AudioPlayoutStep.Wait((targetDelayMs - waitedMs).coerceIn(1L, maxTargetDelayMs.toLong()))
            }
            primed = true
            // Start cleanly at the earliest buffered packet on initial prime.
            nextExpectedSeq = packets.firstKey()
        } else if (!forceDrain) {
            trimExcessDesktopLatencyIfNeeded(lastSampleRate, lastChannels)
        }
        val bufferedMs = bufferedDurationMs()

        // Drop any packets strictly behind nextExpectedSeq.
        while (packets.isNotEmpty() && seqDiff(packets.firstKey(), nextExpectedSeq) < 0) {
            packets.pollFirstEntry()
        }
        if (packets.isEmpty()) {
            return AudioPlayoutStep.Wait(20L)
        }
        val firstKey = packets.firstKey()
        if (firstKey == nextExpectedSeq || forceDrain) {
            val pkt = packets.pollFirstEntry()!!.value
            nextExpectedSeq = pkt.seq + 1
            gapStartedAtMs = 0L
            consecutiveConceals = 0
            hasLastPlayedPts = true
            lastPlayedPtsUs = pkt.ptsUs
            return AudioPlayoutStep.Play(pkt)
        }

        // Proven sequence gap: newer packet(s) are already buffered ahead of `nextExpectedSeq`.
        val missingCount = seqDiff(firstKey, nextExpectedSeq).coerceAtLeast(1)
        if (missingCount > MAX_CONSECUTIVE_CONCEALS) {
            // Large discontinuity: resync immediately to head without long synthetic concealment.
            val pkt = packets.pollFirstEntry()!!.value
            nextExpectedSeq = pkt.seq + 1
            gapStartedAtMs = 0L
            consecutiveConceals = 0
            hasLastPlayedPts = true
            lastPlayedPtsUs = pkt.ptsUs
            return AudioPlayoutStep.Play(pkt)
        }

        if (gapStartedAtMs == 0L) {
            gapStartedAtMs = nowMs
        }
        val gapWaitMs = (nowMs - gapStartedAtMs).coerceAtLeast(0L)
        val allowWaitMs = if (passThroughMode) {
            0L
        } else {
            targetDelayMs.coerceIn(minTargetDelayMs, maxTargetDelayMs).toLong()
        }
        if (!passThroughMode && bufferedMs < targetDelayMs * 2 && gapWaitMs < allowWaitMs) {
            return AudioPlayoutStep.Wait((allowWaitMs - gapWaitMs).coerceIn(1L, allowWaitMs))
        }

        // Missing packet is truly overdue (or 2x targetDelay is already buffered ahead): conceal!
        val missingSeq = nextExpectedSeq
        nextExpectedSeq += 1
        consecutiveConceals += 1
        gapStartedAtMs = nowMs
        return AudioPlayoutStep.Conceal(
            missingSeq = missingSeq,
            sampleRate = lastSampleRate,
            channels = lastChannels,
            durationMs = lastDurationMs
        )
    }

    private fun trimExcessDesktopLatencyIfNeeded(sampleRate: Int, channels: Int) {
        if (!primed || VelaAudioPlayer.isLiveSpeechFormat(sampleRate, channels)) return
        if (bufferedDurationMs() <= targetDelayMs + CATCHUP_TRIM_MARGIN_MS) return
        while (packets.size > 1 && bufferedDurationMs() > targetDelayMs) {
            val oldest = packets.pollFirstEntry()?.value ?: break
            if (seqDiff(oldest.seq, nextExpectedSeq) >= 0) {
                nextExpectedSeq = oldest.seq + 1
            }
            gapStartedAtMs = 0L
            consecutiveConceals = 0
        }
    }

    private fun bufferedDurationMs(): Int {
        var total = 0
        for (pkt in packets.values) {
            total += pkt.durationMs
        }
        return total
    }

    private fun estimateDurationMs(packet: AudioPacket): Int {
        if (packet.codec == VelaAudioPlayer.CODEC_PCM16 && packet.sampleRate > 0 && packet.channels > 0) {
            val frameBytes = packet.channels * 2
            val samples = packet.payload.size / frameBytes
            val ms = ((samples * 1000L) / packet.sampleRate).toInt()
            if (ms in 5..60) return ms
        }
        if (hasLastTiming && seqDiff(packet.seq, lastOfferedSeq) == 1 && packet.ptsUs > lastPtsUs) {
            val deltaMs = ((packet.ptsUs - lastPtsUs) / 1000L).toInt()
            if (deltaMs in 5..40) return deltaMs
        }
        return packet.durationMs.coerceIn(5, 40)
    }

    private fun updateAdaptiveTargetDelay(packet: AudioPacket, nowMs: Long) {
        if (hasLastTiming && packet.ptsUs > lastPtsUs) {
            val expectedDeltaMs = ((packet.ptsUs - lastPtsUs) / 1000f).coerceIn(1f, 100f)
            val actualDeltaMs = (nowMs - lastArrivalMs).coerceAtLeast(0L).toFloat()
            val transitVariationMs = abs(actualDeltaMs - expectedDeltaMs).coerceAtMost(80f)
            ewmaJitterMs += (transitVariationMs - ewmaJitterMs) / 16f
            // Target depth = baseline 12ms + 2 * jitter, strictly clamped into [12ms, 35ms]
            // (or 0ms in pass-through mode when AAudio's native SPSC ring absorbs jitter).
            targetDelayMs = if (passThroughMode) {
                0
            } else {
                (minTargetDelayMs + (ewmaJitterMs * 2f).roundToInt())
                    .coerceIn(minTargetDelayMs, maxTargetDelayMs)
            }
        }
        lastArrivalMs = nowMs
        lastPtsUs = packet.ptsUs
        lastOfferedSeq = packet.seq
        hasLastTiming = true
    }
}

/**
 * Pure JVM-testable PCM16 Packet Loss Concealment (PLC) & recovery crossfade smoother.
 * Prevents harsh clicks/pops when a packet drops by generating exponentially decaying repeats
 * of the last played PCM16 frame and applying a short 2ms linear ramp-in upon stream recovery.
 */
internal class AudioPcmConcealer {
    private var lastFrame: ByteArray = ByteArray(0)
    private var lastFrameSize: Int = 0
    private var consecutiveLossCount: Int = 0
    private var needsRecoveryFadeIn: Boolean = false
    private var concealScratch: ByteArray = ByteArray(0)

    fun reset() {
        lastFrameSize = 0
        consecutiveLossCount = 0
        needsRecoveryFadeIn = false
    }

    /**
     * Records a good PCM16 frame (in-place applying a short fade-in if recovering from loss).
     */
    fun onGoodPcmFrame(pcmBytes: ByteArray, size: Int, sampleRate: Int, channels: Int) {
        if (size <= 0) return
        val frameBytes = channels.coerceIn(1, 2) * 2
        val alignedSize = (size / frameBytes) * frameBytes
        if (alignedSize <= 0) return

        if (needsRecoveryFadeIn) {
            applyLinearFadeIn(pcmBytes, alignedSize, sampleRate, channels)
            needsRecoveryFadeIn = false
        }
        consecutiveLossCount = 0

        if (lastFrame.size < alignedSize) {
            lastFrame = ByteArray(alignedSize)
        }
        System.arraycopy(pcmBytes, 0, lastFrame, 0, alignedSize)
        lastFrameSize = alignedSize
    }

    /**
     * Synthesizes a smooth attenuated concealment PCM16 frame of length `durationMs`.
     * Returns `(buffer, validByteCount)`.
     */
    fun generateConcealmentFrame(
        sampleRate: Int,
        channels: Int,
        durationMs: Int
    ): Pair<ByteArray, Int> {
        val ch = channels.coerceIn(1, 2)
        val frameBytes = ch * 2
        val targetSamples = ((sampleRate.coerceAtLeast(8_000) * durationMs.coerceIn(5, 40)) / 1000)
            .coerceAtLeast(1)
        val targetBytes = targetSamples * frameBytes
        if (concealScratch.size < targetBytes) {
            concealScratch = ByteArray(targetBytes)
        }

        consecutiveLossCount += 1
        needsRecoveryFadeIn = true

        if (lastFrameSize < frameBytes) {
            concealScratch.fill(0, 0, targetBytes)
            return concealScratch to targetBytes
        }

        val startGain = 0.72.pow(consecutiveLossCount.toDouble()).toFloat()
        val endGain = 0.72.pow((consecutiveLossCount + 1).toDouble()).toFloat()
        val srcSamples = lastFrameSize / frameBytes

        for (s in 0 until targetSamples) {
            val t = if (targetSamples > 1) s.toFloat() / (targetSamples - 1).toFloat() else 1f
            val gain = startGain + (endGain - startGain) * t
            val srcSampleIdx = s % srcSamples
            for (c in 0 until ch) {
                val srcOffset = (srcSampleIdx * ch + c) * 2
                val dstOffset = (s * ch + c) * 2
                val lo = lastFrame[srcOffset].toInt() and 0xFF
                val hi = lastFrame[srcOffset + 1].toInt()
                val sample = (hi shl 8) or lo
                val scaled = (sample * gain).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt())
                concealScratch[dstOffset] = (scaled and 0xFF).toByte()
                concealScratch[dstOffset + 1] = ((scaled ushr 8) and 0xFF).toByte()
            }
        }
        return concealScratch to targetBytes
    }

    private fun applyLinearFadeIn(pcmBytes: ByteArray, size: Int, sampleRate: Int, channels: Int) {
        val ch = channels.coerceIn(1, 2)
        val frameBytes = ch * 2
        val totalSamples = size / frameBytes
        val fadeSamples = ((sampleRate.coerceAtLeast(8_000) * 2) / 1000).coerceIn(1, totalSamples)
        for (s in 0 until fadeSamples) {
            val gain = (s + 1).toFloat() / fadeSamples.toFloat()
            for (c in 0 until ch) {
                val offset = (s * ch + c) * 2
                val lo = pcmBytes[offset].toInt() and 0xFF
                val hi = pcmBytes[offset + 1].toInt()
                val sample = (hi shl 8) or lo
                val scaled = (sample * gain).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt())
                pcmBytes[offset] = (scaled and 0xFF).toByte()
                pcmBytes[offset + 1] = ((scaled ushr 8) and 0xFF).toByte()
            }
        }
    }
}

/**
 * Low-latency remote audio player supporting:
 * - Zero-JNI pure-Rust direct mode (`attachDirectNativeClient` -> Rust `rusty-opus` -> single
 *   adaptive 8-35ms SPSC ring -> AAudio) for normal 1.0x desktop audio
 * - Kotlin fallback / variable-speed / Live speech path:
 *   - codec = 1: Opus 48kHz stereo via native Android `MediaCodec("audio/opus")`
 *   - codec = 2: Direct PCM16 little-endian passthrough
 *   - Adaptive 25-60ms [AudioJitterBuffer] with sequence-gap PLC/crossfade smoothing ([AudioPcmConcealer])
 * - Clean [AudioPcmSink] boundary preferring native low-latency [AaudioPcmSink] with instant
 *   fallback to [AudioTrackPcmSink]
 *
 * Threading invariant:
 * - `setMuted()` NEVER acquires `hwLock` on the UI thread; it flips lock-free `AtomicBoolean` flags
 *   and signals the jitter buffer condition so `runAudioLoop` pauses/flushes off the UI thread.
 */
class VelaAudioPlayer internal constructor(
    initialMuted: Boolean = false,
    private val pcmSink: AudioPcmSink = AaudioPcmSink(),
    private val clockMs: () -> Long = { SystemClock.elapsedRealtime() },
    private val unblockExecutor: Executor = defaultUnblockExecutor
) {
    constructor(initialMuted: Boolean = false) : this(
        initialMuted = initialMuted,
        pcmSink = AaudioPcmSink(),
        clockMs = { SystemClock.elapsedRealtime() },
        unblockExecutor = defaultUnblockExecutor
    )

    private val bufferLock = ReentrantLock()
    private val bufferSignal = bufferLock.newCondition()
    private val jitterBuffer = AudioJitterBuffer()
    private val plcConcealer = AudioPcmConcealer()
    private var speechDrainRequested: Boolean = false

    private val released = AtomicBoolean(false)
    private val muted = AtomicBoolean(initialMuted)
    private val flushRequested = AtomicBoolean(false)
    private val pauseAndFlushTrackRequested = AtomicBoolean(false)
    private val playbackSpeedDirty = AtomicBoolean(false)
    private val streamGeneration = AtomicLong(0L)
    private val inBlockingWrite = AtomicBoolean(false)
    private val unblockDispatched = AtomicBoolean(false)
    private val unblockFlushedGen = AtomicLong(0L)

    private val workerLock = Any()
    private val hwLock = Any()
    @Volatile
    private var workerThread: Thread? = null
    private var opusDecoder: MediaCodec? = null
    private var activeCodec: Int = 0
    private var activeSampleRate: Int = 0
    private var activeChannels: Int = 0
    private var pcmScratch: ByteArray = ByteArray(0)
    @Volatile
    private var playbackSpeed: Float = DEFAULT_PLAYBACK_SPEED
    private var appliedPlaybackSpeed: Float = DEFAULT_PLAYBACK_SPEED
    private var lastSpeechWriteAtMs: Long = -1L
    private var speechIdleStopped: Boolean = false
    private var trackNeedsFlush: Boolean = false

    fun isMuted(): Boolean = muted.get()

    fun getPlaybackSpeed(): Float = playbackSpeed

    fun isLiveSpeechActive(): Boolean = isLiveSpeechFormat(activeSampleRate, activeChannels)

    /** Returns the active native AAudio handle when eligible for direct Rust binding, or `0L`. */
    fun currentDirectAaudioHandle(): Long {
        if (released.get() || muted.get()) return 0L
        if (abs(playbackSpeed - DEFAULT_PLAYBACK_SPEED) > 0.01f) return 0L
        if (isLiveSpeechActive()) return 0L
        return pcmSink.currentNativeHandle()
    }

    /**
     * Prepares and returns the active native AAudio handle for direct Rust media binding.
     *
     * Because direct Rust routing bypasses Kotlin `enqueueFrame()` -> `pcmSink.ensurePlaying()`,
     * this synchronously drains any pending `pauseAndFlushTrackRequested` flag (preventing a late
     * worker wakeup from muting the newly bound direct sink) and explicitly calls `ensurePlaying()`
     * to clear any prior `pauseAndFlush()` mute state on the lock-free native AAudio handle.
     */
    fun prepareDirectAaudioHandle(): Long {
        val handle = currentDirectAaudioHandle()
        if (handle <= 0L) return 0L
        if (pauseAndFlushTrackRequested.getAndSet(false)) {
            pcmSink.pauseAndFlush()
        }
        pcmSink.ensurePlaying()
        return pcmSink.currentNativeHandle()
    }

    @Volatile
    private var directAaudioHandleListener: ((Long) -> Unit)? = null

    /** Registers a callback fired whenever the underlying native AAudio handle opens, reopens, or closes. */
    fun setDirectAaudioHandleListener(listener: ((Long) -> Unit)?) {
        directAaudioHandleListener = listener
        pcmSink.setNativeHandleChangedListener(listener)
    }

    private fun notifyDirectAaudioBindingChanged(handle: Long) {
        try {
            directAaudioHandleListener?.invoke(handle)
        } catch (_: Throwable) {
        }
    }

    /** Returns live 6-element AAudio telemetry array when native AAudio is active, or `null`. */
    fun getNativeAudioTelemetry(): LongArray? = pcmSink.getNativeTelemetry()

    internal fun isJitterBufferPassThrough(): Boolean = bufferLock.withLock {
        jitterBuffer.isPassThroughMode
    }

    /**
     * Returns `true` while incoming QUIC desktop audio frames are routed directly inside Rust
     * (`rusty-opus` -> single adaptive SPSC ring -> AAudio) with zero JNI hops.
     */
    val isDirectNativeAudioActive: Boolean
        get() = (pcmSink as? AaudioPcmSink)?.isDirectAudioAttached == true

    /**
     * Attaches this player's native AAudio handle directly onto the Rust QUIC client session handle
     * (`SessionActivity.kt` Wave 1B hook). Automatically stays on Kotlin `AudioTrack` when variable
     * playback speed (`!= 1.0x`) or Live 24kHz mono speech is active.
     */
    fun attachDirectNativeClient(
        clientHandle: Long,
        sampleRate: Int = DEFAULT_SAMPLE_RATE,
        channels: Int = DEFAULT_CHANNELS
    ): Boolean {
        if (released.get() || clientHandle <= 0L) {
            detachDirectNativeClient()
            return false
        }
        if (abs(playbackSpeed - DEFAULT_PLAYBACK_SPEED) > 0.01f) {
            detachDirectNativeClient()
            return false
        }
        val aaudio = pcmSink as? AaudioPcmSink ?: return false
        return synchronized(hwLock) {
            if (released.get()) return@synchronized false
            aaudio.setPlaybackSpeed(playbackSpeed)
            aaudio.attachDirectClient(
                clientHandle = clientHandle,
                sampleRate = sampleRate,
                channels = channels,
                initialMuted = muted.get()
            )
        }
    }

    /**
     * Detaches direct native Rust AAudio intake (e.g. on host switch, disconnect, or variable-speed
     * activation) so incoming frames cleanly route through the JVM `onAudioFrame` path.
     */
    fun detachDirectNativeClient() {
        (pcmSink as? AaudioPcmSink)?.detachDirectClient()
    }

    /**
     * Adjusts pitch-preserving speech playback rate (`0.85x..1.5x`) off the UI thread.
     * Stores the clamped target atomically and wakes the urgent-audio worker to apply it under `hwLock`
     * (never opening/closing AAudio/AudioTrack synchronously on the Android Main thread).
     */
    fun setPlaybackSpeed(rate: Float) {
        val clamped = sanitizePlaybackSpeed(rate)
        val prev = playbackSpeed
        val wasDefaultSpeed = abs(prev - DEFAULT_PLAYBACK_SPEED) <= 0.01f
        val isDefaultSpeed = abs(clamped - DEFAULT_PLAYBACK_SPEED) <= 0.01f
        playbackSpeed = clamped
        if (!isDefaultSpeed) {
            (pcmSink as? AaudioPcmSink)?.detachDirectClient()
        }
        if (wasDefaultSpeed != isDefaultSpeed) {
            notifyDirectAaudioBindingChanged(currentDirectAaudioHandle())
        }
        if (abs(clamped - prev) >= 0.005f || abs(clamped - appliedPlaybackSpeed) >= 0.005f) {
            playbackSpeedDirty.set(true)
            if (!released.get() && pcmSink.currentNativeHandle() > 0L) {
                ensureWorkerStarted()
            }
            if (bufferLock.tryLock()) {
                try {
                    bufferSignal.signalAll()
                } finally {
                    bufferLock.unlock()
                }
            }
        }
    }

    /**
     * `<10ms` barge-in flush: immediately drops queued jitter frames, resets PLC state, and
     * pauses/flushes the active audio sink off the caller thread without muting future speech turns.
     */
    fun flushImmediate() {
        resetStream()
    }

    /**
     * Signals clean end-of-turn for Live 24kHz mono speech (`turn_complete`):
     * plays out any remaining queued speech packets for the current turn and then immediately
     * invokes `pcmSink.drainAndStop()` without waiting for the idle fallback timeout.
     */
    fun drainTurnSpeech() {
        if (released.get() || muted.get() || workerThread == null) return
        bufferLock.withLock {
            if (!released.get() && !muted.get()) {
                speechDrainRequested = true
                bufferSignal.signalAll()
            }
        }
    }

    /**
     * Lock-free UI-safe mute toggle. Never blocks on `hwLock` or `AudioTrack.write(...)`.
     */
    fun setMuted(muted: Boolean) {
        val prev = this.muted.getAndSet(muted)
        val hasDirectNativeHandle = pcmSink.currentNativeHandle() > 0L ||
            (pcmSink as? AaudioPcmSink)?.isDirectAudioAttached == true
        if (muted) {
            if (hasDirectNativeHandle) {
                pcmSink.setDirectMuted(true)
            }
            if (!prev) {
                flushRequested.set(true)
                pauseAndFlushTrackRequested.set(true)
                // Signal the audio thread promptly (only acquires the short non-blocking bufferLock).
                if (bufferLock.tryLock()) {
                    try {
                        speechDrainRequested = false
                        jitterBuffer.reset()
                        bufferSignal.signalAll()
                    } finally {
                        bufferLock.unlock()
                    }
                }
            }
        } else if (prev && hasDirectNativeHandle) {
            // Unmuting while a native AAudio handle is already open: drain any queued flush and
            // clear native mute synchronously so direct Rust audio resumes immediately.
            if (pauseAndFlushTrackRequested.getAndSet(false)) {
                pcmSink.pauseAndFlush()
            }
            pcmSink.ensurePlaying()
            if (pcmSink !is AaudioPcmSink) {
                pcmSink.setDirectMuted(false)
            }
        }
        if (prev != muted) {
            notifyDirectAaudioBindingChanged(currentDirectAaudioHandle())
        }
    }

    /**
     * Lock-free, non-blocking UI-safe stream flush for barge-in, host switches, and new-host dials.
     * Bumps the generation fence, clears queued jitter packets, and wakes the single audio writer
     * thread to perform ONE idempotent `pause(); flush()` off the UI thread (zero UI-thread binder
     * stall, zero redundant flushes). If the audio writer is currently blocked inside a synchronous
     * `AudioTrack.write(...)`, dispatches a single coalesced off-thread unblock and deduplicates
     * the writer's follow-up flush.
     */
    fun resetStream() {
        if (released.get()) return
        val targetGen = streamGeneration.incrementAndGet()
        flushRequested.set(true)
        pauseAndFlushTrackRequested.set(true)
        bufferLock.withLock {
            speechDrainRequested = false
            jitterBuffer.reset()
            bufferSignal.signalAll()
        }
        val needsBlockingUnblock = inBlockingWrite.get()
        val needsDirectNativeFlush = workerThread == null && pcmSink.currentNativeHandle() > 0L
        if ((needsBlockingUnblock || needsDirectNativeFlush) && unblockDispatched.compareAndSet(false, true)) {
            unblockExecutor.execute {
                try {
                    if (!released.get()) {
                        if (inBlockingWrite.get()) {
                            val genAtUnblock = maxOf(targetGen, streamGeneration.get())
                            unblockFlushedGen.accumulateAndGet(genAtUnblock, ::maxOf)
                            pcmSink.pauseAndFlush()
                        } else {
                            while (!released.get() &&
                                workerThread == null &&
                                pcmSink.currentNativeHandle() > 0L &&
                                pauseAndFlushTrackRequested.getAndSet(false)
                            ) {
                                val genAtUnblock = maxOf(targetGen, streamGeneration.get())
                                unblockFlushedGen.accumulateAndGet(genAtUnblock, ::maxOf)
                                pcmSink.pauseAndFlush()
                                if (!muted.get() && pcmSink.currentNativeHandle() > 0L) {
                                    // `resetStream()` flushed stale audio while unmuted; immediately
                                    // clear native mute so direct Rust AAudio never stays stuck silent.
                                    pcmSink.ensurePlaying()
                                }
                            }
                        }
                    }
                } catch (_: Throwable) {
                } finally {
                    unblockDispatched.set(false)
                }
            }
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
        val gen = streamGeneration.get()

        ensureWorkerStarted()
        val nowMs = clockMs()
        val packet = AudioPacket(
            seq = seq,
            ptsUs = ptsUs,
            sampleRate = normalizedRate,
            channels = normalizedChannels,
            codec = codec,
            payload = payload,
            arrivalMs = nowMs,
            streamGen = gen
        )
        bufferLock.withLock {
            if (!released.get() && !muted.get() && streamGeneration.get() == gen) {
                speechDrainRequested = false
                jitterBuffer.offer(packet, nowMs)
                bufferSignal.signal()
            }
        }
    }

    fun release() {
        if (!released.compareAndSet(false, true)) return
        detachDirectNativeClient()
        streamGeneration.incrementAndGet()
        bufferLock.withLock {
            speechDrainRequested = false
            jitterBuffer.reset()
            bufferSignal.signalAll()
        }
        // Unblock any blocking AudioTrack.write(...) BEFORE joining or touching hwLock (prevents UI ANR).
        if (inBlockingWrite.get()) {
            pcmSink.pauseAndFlush()
        }
        val thread = synchronized(workerLock) {
            val t = workerThread
            workerThread = null
            t
        }
        thread?.interrupt()
        if (thread != null && Thread.currentThread() !== thread) {
            try {
                thread.join(250L)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
        }
        if (thread == null || !thread.isAlive) {
            synchronized(hwLock) {
                releaseHardwareLocked()
            }
        }
    }

    private fun ensureWorkerStarted() {
        if (workerThread != null) return
        synchronized(workerLock) {
            if (workerThread != null || released.get()) return
            val t = Thread({ runAudioLoop() }, "vela-audio-player").apply {
                isDaemon = true
            }
            workerThread = t
            t.start()
        }
    }

    private fun handlePendingPauseAndFlushLocked(currentActiveGen: Long): Long {
        if (!pauseAndFlushTrackRequested.getAndSet(false)) return currentActiveGen
        val latestGen = streamGeneration.get()
        val alreadyUnblockFlushed = unblockFlushedGen.get() >= latestGen
        val hasDirectNativeHandle = pcmSink.currentNativeHandle() > 0L
        if ((trackNeedsFlush || hasDirectNativeHandle) && !alreadyUnblockFlushed) {
            pcmSink.pauseAndFlush()
            if (!muted.get() && pcmSink.currentNativeHandle() > 0L) {
                // `resetStream()` flushed stale audio while unmuted; immediately clear native mute
                // so a concurrent direct Rust AAudio bind can never remain stuck silent.
                pcmSink.ensurePlaying()
            }
        }
        trackNeedsFlush = false
        plcConcealer.reset()
        lastSpeechWriteAtMs = -1L
        speechIdleStopped = true
        if (muted.get()) {
            bufferLock.withLock {
                speechDrainRequested = false
                jitterBuffer.reset()
            }
        }
        if (flushRequested.getAndSet(false)) {
            try {
                opusDecoder?.flush()
            } catch (_: Throwable) {
            }
        }
        return latestGen
    }

    private fun handlePendingPlaybackSpeedLocked() {
        if (!playbackSpeedDirty.getAndSet(false)) return
        val target = playbackSpeed
        if (abs(target - appliedPlaybackSpeed) < 0.01f) return
        if (activeSampleRate > 0 || pcmSink.currentNativeHandle() > 0L) {
            pcmSink.setPlaybackSpeed(target)
            appliedPlaybackSpeed = target
        }
    }

    private fun runAudioLoop() {
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        } catch (_: Throwable) {
        }

        var opusBufferInfo: MediaCodec.BufferInfo? = null
        var activeStreamGen = streamGeneration.get()
        try {
            while (!released.get() && !Thread.currentThread().isInterrupted) {
                if (pauseAndFlushTrackRequested.get() || playbackSpeedDirty.get()) {
                    synchronized(hwLock) {
                        activeStreamGen = handlePendingPauseAndFlushLocked(activeStreamGen)
                        handlePendingPlaybackSpeedLocked()
                    }
                }

                var drainSpeechNow = false
                val step: AudioPlayoutStep = bufferLock.withLock {
                    if (released.get()) return@withLock AudioPlayoutStep.Wait(0L)
                    if (muted.get()) {
                        speechDrainRequested = false
                        jitterBuffer.reset()
                        try {
                            bufferSignal.await(100L, java.util.concurrent.TimeUnit.MILLISECONDS)
                        } catch (_: InterruptedException) {
                            Thread.currentThread().interrupt()
                        }
                        return@withLock AudioPlayoutStep.Wait(0L)
                    }
                    val forceDrain = speechDrainRequested
                    val next = jitterBuffer.pollNext(clockMs(), forceDrain = forceDrain)
                    if (next is AudioPlayoutStep.Wait) {
                        if (speechDrainRequested && jitterBuffer.size == 0) {
                            speechDrainRequested = false
                            jitterBuffer.reset()
                            drainSpeechNow = true
                            return@withLock next
                        }
                        val effectiveWaitMs = if (lastSpeechWriteAtMs >= 0L && !speechIdleStopped) {
                            val elapsed = (clockMs() - lastSpeechWriteAtMs).coerceAtLeast(0L)
                            val remaining = (SPEECH_IDLE_DRAIN_STOP_MS - elapsed).coerceAtLeast(10L)
                            minOf(next.waitMs, remaining)
                        } else {
                            next.waitMs
                        }
                        if (effectiveWaitMs > 0L) {
                            try {
                                bufferSignal.await(effectiveWaitMs, java.util.concurrent.TimeUnit.MILLISECONDS)
                            } catch (_: InterruptedException) {
                                Thread.currentThread().interrupt()
                            }
                        }
                        if (speechDrainRequested && jitterBuffer.size == 0) {
                            speechDrainRequested = false
                            jitterBuffer.reset()
                            drainSpeechNow = true
                        }
                    }
                    next
                }

                if (pauseAndFlushTrackRequested.get() || playbackSpeedDirty.get()) {
                    synchronized(hwLock) {
                        activeStreamGen = handlePendingPauseAndFlushLocked(activeStreamGen)
                        handlePendingPlaybackSpeedLocked()
                    }
                }

                if (released.get() || muted.get()) continue

                when (step) {
                    is AudioPlayoutStep.Wait -> {
                        // Clean turn-boundary hygiene for Live 24kHz mono speech:
                        // Either `turn_complete` (`drainTurnSpeech()`) signaled an immediate clean drain
                        // once queued speech packets finished writing, or idle fallback elapsed
                        // (`SPEECH_IDLE_DRAIN_STOP_MS = 200ms`) before the 160ms AudioTrack ring starves.
                        val shouldDrainByIdle = if (lastSpeechWriteAtMs >= 0L && !speechIdleStopped) {
                            (clockMs() - lastSpeechWriteAtMs).coerceAtLeast(0L) >= SPEECH_IDLE_DRAIN_STOP_MS
                        } else {
                            false
                        }
                        if (drainSpeechNow || shouldDrainByIdle) {
                            synchronized(hwLock) {
                                if (!released.get() &&
                                    !muted.get() &&
                                    !speechIdleStopped &&
                                    lastSpeechWriteAtMs >= 0L &&
                                    isLiveSpeechFormat(activeSampleRate, activeChannels)
                                ) {
                                    pcmSink.drainAndStop()
                                    trackNeedsFlush = false
                                    lastSpeechWriteAtMs = -1L
                                    speechIdleStopped = true
                                }
                            }
                        }
                        continue
                    }
                    is AudioPlayoutStep.Play -> {
                        val packet = step.packet
                        synchronized(hwLock) {
                            activeStreamGen = handlePendingPauseAndFlushLocked(activeStreamGen)
                            handlePendingPlaybackSpeedLocked()
                            if (released.get() || muted.get()) return@synchronized
                            val latestGen = streamGeneration.get()
                            if (packet.streamGen != latestGen) {
                                return@synchronized
                            }
                            if (packet.streamGen != activeStreamGen) {
                                activeStreamGen = packet.streamGen
                                if (trackNeedsFlush && unblockFlushedGen.get() < activeStreamGen) {
                                    pcmSink.pauseAndFlush()
                                }
                                trackNeedsFlush = false
                                plcConcealer.reset()
                                try {
                                    opusDecoder?.flush()
                                } catch (_: Throwable) {
                                }
                            }
                            if (flushRequested.getAndSet(false)) {
                                plcConcealer.reset()
                                try {
                                    opusDecoder?.flush()
                                } catch (_: Throwable) {
                                }
                            }
                            if (!ensurePipelineLocked(packet.codec, packet.sampleRate, packet.channels)) {
                                return@synchronized
                            }
                            if (!pcmSink.ensurePlaying()) {
                                releaseHardwareLocked()
                                return@synchronized
                            }
                            when (packet.codec) {
                                CODEC_PCM16 -> {
                                    val copy = packet.payload.copyOf()
                                    plcConcealer.onGoodPcmFrame(copy, copy.size, packet.sampleRate, packet.channels)
                                    writePcmLocked(copy, copy.size, packet.streamGen)
                                }
                                CODEC_OPUS -> {
                                    if (useNativeOpusFastPath()) {
                                        if (!writeOpusNativeLocked(packet.payload, packet.streamGen) &&
                                            !released.get() &&
                                            !muted.get() &&
                                            ensureOpusMediaCodecLocked(packet.sampleRate, packet.channels)
                                        ) {
                                            val info = opusBufferInfo ?: MediaCodec.BufferInfo().also { opusBufferInfo = it }
                                            decodeAndPlayOpusLocked(packet, info)
                                        }
                                    } else if (ensureOpusMediaCodecLocked(packet.sampleRate, packet.channels)) {
                                        val info = opusBufferInfo ?: MediaCodec.BufferInfo().also { opusBufferInfo = it }
                                        decodeAndPlayOpusLocked(packet, info)
                                    }
                                }
                            }
                        }
                    }
                    is AudioPlayoutStep.Conceal -> {
                        synchronized(hwLock) {
                            if (released.get() || muted.get() || activeSampleRate <= 0) return@synchronized
                            if (streamGeneration.get() != activeStreamGen) return@synchronized
                            if (!pcmSink.ensurePlaying()) {
                                releaseHardwareLocked()
                                return@synchronized
                            }
                            if (activeCodec == CODEC_OPUS && useNativeOpusFastPath()) {
                                if (writeOpusNativeLocked(null, activeStreamGen)) {
                                    return@synchronized
                                }
                            }
                            val (concealBuf, concealBytes) = plcConcealer.generateConcealmentFrame(
                                sampleRate = step.sampleRate,
                                channels = step.channels,
                                durationMs = step.durationMs
                            )
                            writePcmLocked(concealBuf, concealBytes, activeStreamGen)
                        }
                    }
                }
            }
        } finally {
            synchronized(hwLock) {
                releaseHardwareLocked()
            }
        }
    }

    private fun useNativeOpusFastPath(): Boolean =
        pcmSink.supportsNativeOpus() && abs(playbackSpeed - DEFAULT_PLAYBACK_SPEED) <= 0.01f

    private fun ensureOpusMediaCodecLocked(sampleRate: Int, channels: Int): Boolean {
        if (opusDecoder != null) return true
        return try {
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
            true
        } catch (_: Throwable) {
            releaseHardwareLocked()
            false
        }
    }

    private fun writeOpusNativeLocked(opusBytes: ByteArray?, writeGen: Long): Boolean {
        if (released.get() || muted.get()) return false
        inBlockingWrite.set(true)
        val ok = try {
            pcmSink.writeOpus(opusBytes)
        } finally {
            inBlockingWrite.set(false)
        }
        if (ok) {
            trackNeedsFlush = true
            if (streamGeneration.get() == writeGen && isLiveSpeechFormat(activeSampleRate, activeChannels)) {
                lastSpeechWriteAtMs = clockMs()
                speechIdleStopped = false
            }
        }
        return ok
    }

    private fun syncJitterPassThroughModeLocked(codec: Int) {
        val enablePassThrough = codec == CODEC_OPUS && useNativeOpusFastPath()
        bufferLock.withLock {
            jitterBuffer.setPassThroughMode(enablePassThrough)
        }
    }

    private fun ensurePipelineLocked(codec: Int, sampleRate: Int, channels: Int): Boolean {
        val formatChanged = activeCodec != codec ||
            activeSampleRate != sampleRate ||
            activeChannels != channels

        if (!formatChanged && activeSampleRate > 0) {
            syncJitterPassThroughModeLocked(codec)
            if (codec == CODEC_PCM16 || useNativeOpusFastPath() || opusDecoder != null) {
                return true
            }
            return ensureOpusMediaCodecLocked(sampleRate, channels)
        }

        releaseHardwareLocked()
        plcConcealer.reset()
        return try {
            val targetSpeed = playbackSpeed
            // Propagate target speed before configure() so AaudioPcmSink picks the right backend
            // without opening and immediately closing a native AAudio stream.
            pcmSink.setPlaybackSpeed(targetSpeed)
            if (!pcmSink.configure(sampleRate, channels)) return false
            appliedPlaybackSpeed = targetSpeed
            playbackSpeedDirty.set(false)

            if (codec == CODEC_OPUS && !useNativeOpusFastPath()) {
                if (!ensureOpusMediaCodecLocked(sampleRate, channels)) return false
            }

            activeCodec = codec
            activeSampleRate = sampleRate
            activeChannels = channels
            syncJitterPassThroughModeLocked(codec)
            true
        } catch (_: Throwable) {
            releaseHardwareLocked()
            false
        }
    }

    private fun decodeAndPlayOpusLocked(
        packet: AudioPacket,
        bufferInfo: MediaCodec.BufferInfo
    ) {
        val decoder = opusDecoder ?: return
        try {
            var inputIndex = decoder.dequeueInputBuffer(CODEC_INPUT_TIMEOUT_US)
            var inputRetries = 0
            while (inputIndex < 0 && inputRetries < 2 && !released.get() && !muted.get()) {
                // Drain output buffers first to relieve MediaCodec backpressure before retrying input dequeue.
                drainOpusOutputsLocked(decoder, bufferInfo, CODEC_OUTPUT_TIMEOUT_US)
                if (opusDecoder !== decoder || released.get() || muted.get()) return
                inputIndex = decoder.dequeueInputBuffer(CODEC_INPUT_TIMEOUT_US)
                inputRetries += 1
            }
            if (inputIndex >= 0) {
                val inputBuf = decoder.getInputBuffer(inputIndex)
                if (inputBuf != null) {
                    inputBuf.clear()
                    val toCopy = packet.payload.size.coerceAtMost(inputBuf.capacity())
                    inputBuf.put(packet.payload, 0, toCopy)
                    decoder.queueInputBuffer(inputIndex, 0, toCopy, packet.ptsUs, 0)
                }
            }
            drainOpusOutputsLocked(decoder, bufferInfo, CODEC_OUTPUT_TIMEOUT_US)
        } catch (_: Throwable) {
            releaseHardwareLocked()
        }
    }

    private fun drainOpusOutputsLocked(
        decoder: MediaCodec,
        bufferInfo: MediaCodec.BufferInfo,
        initialTimeoutUs: Long
    ) {
        var timeoutUs = initialTimeoutUs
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
                        plcConcealer.onGoodPcmFrame(pcmScratch, size, activeSampleRate, activeChannels)
                        writePcmLocked(pcmScratch, size, streamGeneration.get())
                    }
                    decoder.releaseOutputBuffer(outputIndex, false)
                }
                outputIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    // Output stays PCM16 at configured 48kHz stereo.
                }
                else -> break
            }
        }
    }

    private fun writePcmLocked(pcmBytes: ByteArray, size: Int, writeGen: Long) {
        if (size <= 0 || released.get() || muted.get()) return
        inBlockingWrite.set(true)
        val ok = try {
            pcmSink.writePcm(pcmBytes, size)
        } finally {
            inBlockingWrite.set(false)
        }
        if (!ok) {
            releaseHardwareLocked()
        } else {
            trackNeedsFlush = true
            if (streamGeneration.get() == writeGen && isLiveSpeechFormat(activeSampleRate, activeChannels)) {
                lastSpeechWriteAtMs = clockMs()
                speechIdleStopped = false
            }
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
        pcmSink.release()
        plcConcealer.reset()
        activeCodec = 0
        activeSampleRate = 0
        activeChannels = 0
        bufferLock.withLock {
            jitterBuffer.setPassThroughMode(false)
        }
        appliedPlaybackSpeed = DEFAULT_PLAYBACK_SPEED
        lastSpeechWriteAtMs = -1L
        speechIdleStopped = false
        trackNeedsFlush = false
    }

    companion object {
        const val CODEC_OPUS: Int = 1
        const val CODEC_PCM16: Int = 2
        const val DEFAULT_SAMPLE_RATE: Int = 48_000
        const val DEFAULT_CHANNELS: Int = 2
        const val MIN_PLAYBACK_SPEED: Float = 0.85f
        const val MAX_PLAYBACK_SPEED: Float = 1.5f
        const val DEFAULT_PLAYBACK_SPEED: Float = 1.0f
        const val DEFAULT_OPUS_PRE_SKIP_SAMPLES: Int = 312
        const val DEFAULT_OPUS_SEEK_PREROLL_NS: Long = 80_000_000L
        const val OPUS_HEAD_BYTES: Int = 19

        private const val CODEC_INPUT_TIMEOUT_US: Long = 5_000L
        private const val CODEC_OUTPUT_TIMEOUT_US: Long = 4_000L
        internal const val SPEECH_IDLE_DRAIN_STOP_MS: Long = 200L

        private val defaultUnblockExecutor: Executor = Executors.newSingleThreadExecutor { r ->
            Thread(r, "vela-audio-unblock").apply { isDaemon = true }
        }

        internal fun isLiveSpeechFormat(sampleRate: Int, channels: Int): Boolean =
            channels == 1 && sampleRate in 8_000..24_000

        internal fun resolveAudioContentType(sampleRate: Int, channels: Int): Int =
            if (isLiveSpeechFormat(sampleRate, channels)) {
                AudioAttributes.CONTENT_TYPE_SPEECH
            } else {
                AudioAttributes.CONTENT_TYPE_UNKNOWN
            }

        internal fun sanitizePlaybackSpeed(rate: Float): Float =
            if (rate.isFinite()) rate.coerceIn(MIN_PLAYBACK_SPEED, MAX_PLAYBACK_SPEED) else DEFAULT_PLAYBACK_SPEED

        internal fun applyAndroidPlaybackSpeed(track: AudioTrack, speed: Float) {
            try {
                track.playbackParams = PlaybackParams()
                    .setSpeed(speed)
                    .setPitch(1.0f)
            } catch (_: Throwable) {
            }
        }

        internal fun computeStartThresholdFrames(bufferSizeInFrames: Int, sampleRate: Int): Int {
            val cap = bufferSizeInFrames.coerceAtLeast(1)
            val fifteenMsFrames = ((sampleRate.coerceAtLeast(8_000) * 15) / 1000).coerceAtLeast(1)
            return minOf(cap, fifteenMsFrames)
        }

        internal fun shouldReconfigureForRouteBuffer(currentBufBytes: Int, newBufBytes: Int): Boolean {
            if (currentBufBytes <= 0 || newBufBytes <= 0) return false
            return newBufBytes < (currentBufBytes * 3) / 4 || newBufBytes > (currentBufBytes * 5) / 4
        }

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
            val ch = channels.coerceIn(1, 2)
            val frameBytes = ch * 2
            val sr = sampleRate.coerceAtLeast(8_000)
            val minAligned = minBufferBytes.coerceAtLeast(frameBytes)
            val isSpeech = isLiveSpeechFormat(sr, ch)
            val floorMs = if (isSpeech) 80 else 30
            val capMs = if (isSpeech) 160 else 80
            val floorBytes = ((sr * floorMs) / 1000) * frameBytes
            val capBytes = ((sr * capMs) / 1000) * frameBytes
            // Keep 2x minBuf on low-latency outputs (<=capMs), but never blindly double an already
            // huge HAL minimum (e.g. >capMs on Bluetooth A2DP) into a 640ms+ buffer.
            val doubledOrCapped = if (minAligned >= capBytes) {
                minAligned
            } else {
                minOf(minAligned * 2, capBytes)
            }
            val raw = maxOf(minAligned, floorBytes, doubledOrCapped)
            val rem = raw % frameBytes
            return if (rem == 0) raw else raw + (frameBytes - rem)
        }
    }
}
