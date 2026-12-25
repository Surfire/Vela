package app.vela.android.audio

import android.media.AudioAttributes
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class VelaAudioPlayerPlaybackSpeedTest {

    @Test
    fun setPlaybackSpeedClampsBoundsAndPreservesAcrossReconfigure() {
        val observedSpeeds = CopyOnWriteArrayList<Float>()
        val speedCallerThreadNames = CopyOnWriteArrayList<String>()
        val configuredFormats = CopyOnWriteArrayList<Pair<Int, Int>>()

        val fakeSink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean {
                configuredFormats += (sampleRate to channels)
                return true
            }

            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean = true
            override fun setPlaybackSpeed(rate: Float) {
                observedSpeeds += rate
                speedCallerThreadNames += Thread.currentThread().name
            }

            override fun pauseAndFlush() {}
            override fun release() {}
        }

        val nowMs = AtomicLong(0L)
        val player = VelaAudioPlayer(initialMuted = false, pcmSink = fakeSink, clockMs = { nowMs.get() })
        try {
            player.setPlaybackSpeed(0.25f)
            assertEquals(0.85f, player.getPlaybackSpeed(), 0.001f)

            player.setPlaybackSpeed(2.75f)
            assertEquals(1.5f, player.getPlaybackSpeed(), 0.001f)

            player.setPlaybackSpeed(Float.NaN)
            assertEquals(1.0f, player.getPlaybackSpeed(), 0.001f)

            player.setPlaybackSpeed(1.18f)
            assertEquals(1.18f, player.getPlaybackSpeed(), 0.001f)
            // Zero UI-thread hardware I/O or zombie AudioTrack before any audio frame arrives!
            assertTrue("setPlaybackSpeed must not touch pcmSink on caller thread before audio arrives", observedSpeeds.isEmpty())
            assertTrue("No zombie sink configure before audio arrives", configuredFormats.isEmpty())

            // Feed 24kHz mono AI PCM16 frames -> pipeline configures (24000, 1) and applies 1.18f on audio worker!
            val pcm24k = ByteArray(24_000 * 2 / 50) { 0x22 } // 20ms mono @ 24kHz = 960 bytes
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = pcm24k)
            nowMs.set(20L)
            player.enqueueFrame(seq = 2, ptsUs = 20_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = pcm24k)
            nowMs.set(45L)
            player.enqueueFrame(seq = 3, ptsUs = 40_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = pcm24k)

            val deadline = System.currentTimeMillis() + 2_000L
            while (configuredFormats.isEmpty() && System.currentTimeMillis() < deadline) {
                Thread.sleep(10L)
            }
            assertEquals(listOf(24_000 to 1), configuredFormats)
            assertEquals(listOf(1.18f), observedSpeeds)
            assertEquals(listOf("vela-audio-player"), speedCallerThreadNames)

            // Duplicate setPlaybackSpeed within 0.01f must be deduplicated cleanly (no extra PlaybackParams glitch!)
            player.setPlaybackSpeed(1.183f)
            Thread.sleep(60L)
            assertEquals("Duplicate speed within 0.01f must not re-apply to sink", 1, observedSpeeds.size)

            // Genuine speed change applies asynchronously on vela-audio-player thread
            player.setPlaybackSpeed(1.30f)
            val speedDeadline = System.currentTimeMillis() + 2_000L
            while (observedSpeeds.size < 2 && System.currentTimeMillis() < speedDeadline) {
                Thread.sleep(10L)
            }
            assertEquals(listOf(1.18f, 1.30f), observedSpeeds)
            assertTrue(speedCallerThreadNames.all { it == "vela-audio-player" })
        } finally {
            player.release()
        }
    }

    @Test
    fun aaudioPcmSinkDelegatesToFallbackForVariableSpeedAndReopensNativeWhenResetToNormal() {
        var openCount = 0
        var closeCount = 0
        val nativeWrites = AtomicInteger(0)
        val fakeBridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long {
                openCount += 1
                return 100L + openCount
            }

            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int {
                nativeWrites.incrementAndGet()
                return count
            }

            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun close(handle: Long) {
                closeCount += 1
            }
        }

        val fallbackSpeeds = CopyOnWriteArrayList<Float>()
        val fallbackFormats = CopyOnWriteArrayList<Pair<Int, Int>>()
        var fallbackWrites = 0
        var fallbackReleased = 0
        val fakeFallback = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean {
                fallbackFormats += (sampleRate to channels)
                return true
            }

            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
                fallbackWrites += 1
                return true
            }

            override fun setPlaybackSpeed(rate: Float) {
                fallbackSpeeds += rate
            }

            override fun pauseAndFlush() {}
            override fun release() {
                fallbackReleased += 1
            }
        }

        val sink = AaudioPcmSink(bridge = fakeBridge, fallbackSink = fakeFallback)

        // 1. At default 1.0f speed, uses native AAudio cleanly
        assertTrue(sink.configure(48_000, 2))
        assertTrue(sink.isUsingNativeAaudio)
        assertFalse(sink.isUsingFallback)

        val pcm48k = ByteArray(64) { 0x11 }
        assertTrue(sink.writePcm(pcm48k, pcm48k.size))
        assertEquals(1, nativeWrites.get())

        // 2. Switching live speed to 1.22f immediately closes native AAudio and delegates to fallbackSink
        sink.setPlaybackSpeed(1.22f)
        assertFalse(sink.isUsingNativeAaudio)
        assertTrue(sink.isUsingFallback)
        assertTrue(closeCount >= 1)
        assertTrue(fallbackSpeeds.contains(1.22f))

        // Writing audio at 1.22f goes to fallbackSink and never tries to reopen AAudio
        val opensBeforeVariableWrite = openCount
        assertTrue(sink.writePcm(pcm48k, pcm48k.size))
        assertEquals(opensBeforeVariableWrite, openCount)
        assertEquals(1, fallbackWrites)

        // Reconfiguring to 24kHz mono while speed != 1.0f stays on fallbackSink without touching native AAudio
        assertTrue(sink.configure(24_000, 1))
        assertFalse(sink.isUsingNativeAaudio)
        assertTrue(sink.isUsingFallback)
        assertEquals(opensBeforeVariableWrite, openCount)
        assertEquals(24_000 to 1, fallbackFormats.last())

        // 3. Resetting speed to 1.0f and reconfiguring for 48kHz desktop audio re-enables native AAudio!
        sink.setPlaybackSpeed(1.0f)
        assertTrue(sink.configure(48_000, 2))
        assertTrue(sink.isUsingNativeAaudio)
        assertFalse(sink.isUsingFallback)
        assertTrue(fallbackReleased >= 1)
        assertTrue(sink.writePcm(pcm48k, pcm48k.size))
        assertEquals(2, nativeWrites.get())

        sink.release()
    }

    @Test
    fun flushImmediateDrainsJitterQueueAndUnblocksPlaybackForNextTurn() {
        val writtenTags = CopyOnWriteArrayList<Int>()
        val pauseFlushes = AtomicInteger(0)
        val flushThreadNames = CopyOnWriteArrayList<String>()
        val enteredWrite = CountDownLatch(1)
        val unblockWrite = CountDownLatch(1)
        val holdNextWrite = AtomicBoolean(false)
        val nextTurnPlayed = CountDownLatch(2)

        val sink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
                if (size >= 20) {
                    val tag = pcmBytes[size - 1].toInt() and 0xFF
                    writtenTags += tag
                    if (holdNextWrite.compareAndSet(true, false)) {
                        enteredWrite.countDown()
                        unblockWrite.await(2, TimeUnit.SECONDS)
                        return true
                    }
                    if (tag == 0x77) {
                        nextTurnPlayed.countDown()
                    }
                }
                return true
            }

            override fun pauseAndFlush() {
                pauseFlushes.incrementAndGet()
                flushThreadNames += Thread.currentThread().name
                unblockWrite.countDown()
            }

            override fun release() {}
        }

        val nowMs = AtomicLong(0L)
        val callerThreadName = Thread.currentThread().name
        val player = VelaAudioPlayer(initialMuted = false, pcmSink = sink, clockMs = { nowMs.get() })
        try {
            val oldTurnPcm = ByteArray(24_000 * 2 / 50) { 0x33 }
            val newTurnPcm = ByteArray(24_000 * 2 / 50) { 0x77 }

            holdNextWrite.set(true)
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = oldTurnPcm)
            nowMs.set(20L)
            player.enqueueFrame(seq = 2, ptsUs = 20_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = oldTurnPcm)
            nowMs.set(45L)
            player.enqueueFrame(seq = 3, ptsUs = 40_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = oldTurnPcm)
            player.enqueueFrame(seq = 4, ptsUs = 60_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = oldTurnPcm)

            assertTrue("Audio worker should enter writePcm()", enteredWrite.await(2, TimeUnit.SECONDS))

            val t0 = System.nanoTime()
            player.flushImmediate()
            val flushMs = (System.nanoTime() - t0) / 1_000_000L
            assertTrue("flushImmediate() must be < 50ms even when sink write is blocking (took ${flushMs}ms)", flushMs < 50L)
            assertTrue("Off-thread unblock must invoke pauseAndFlush()", unblockWrite.await(2, TimeUnit.SECONDS))

            // Next AI speech turn arrives immediately and plays cleanly
            nowMs.set(100L)
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = newTurnPcm)
            nowMs.set(120L)
            player.enqueueFrame(seq = 2, ptsUs = 20_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = newTurnPcm)
            nowMs.set(145L)
            player.enqueueFrame(seq = 3, ptsUs = 40_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = newTurnPcm)

            assertTrue("Post-flush AI turn must play immediately", nextTurnPlayed.await(2, TimeUnit.SECONDS))
            assertTrue(writtenTags.contains(0x77))
            assertEquals("Single deduplicated flush (never triple-flush)", 1, pauseFlushes.get())
            assertFalse("pauseAndFlush() must NEVER run synchronously on caller/UI thread", flushThreadNames.contains(callerThreadName))
        } finally {
            player.release()
        }
    }

    @Test
    fun jitterBufferBuffersOverFiveSecondsOf24kMonoSpeechWithoutDropsWhileKeepingTightDesktopCap() {
        // 1. 24kHz mono Live TTS: 150 x 40ms chunks (= 6.0s) offered in a burst must ALL survive with 0 drops.
        val speechJb = AudioJitterBuffer()
        val chunk40ms = ByteArray(1_920) { 0x11 } // 960 samples @ 24kHz mono PCM16
        for (seq in 1..150) {
            speechJb.offer(
                AudioPacket(
                    seq = seq,
                    ptsUs = (seq - 1) * 40_000L,
                    sampleRate = 24_000,
                    channels = 1,
                    codec = VelaAudioPlayer.CODEC_PCM16,
                    payload = chunk40ms
                ),
                nowMs = seq * 10L
            )
        }
        assertEquals("24kHz mono speech queue must retain all 150 burst packets without mid-sentence drops", 150, speechJb.size)

        val playedSeqs = mutableListOf<Int>()
        while (true) {
            val step = speechJb.pollNext(nowMs = 2_000L)
            if (step is AudioPlayoutStep.Play) {
                playedSeqs += step.packet.seq
            } else {
                break
            }
        }
        assertEquals((1..150).toList(), playedSeqs)

        // 2. 48kHz stereo desktop audio must retain its tight 24-packet lip-sync ceiling.
        val desktopJb = AudioJitterBuffer()
        val opusFrame = ByteArray(96) { 0x22 }
        for (seq in 1..40) {
            desktopJb.offer(
                AudioPacket(
                    seq = seq,
                    ptsUs = (seq - 1) * 20_000L,
                    sampleRate = 48_000,
                    channels = 2,
                    codec = VelaAudioPlayer.CODEC_OPUS,
                    payload = opusFrame,
                    durationMs = 20
                ),
                nowMs = seq * 5L
            )
        }
        assertEquals(AudioJitterBuffer.MAX_BUFFERED_PACKETS, desktopJb.size)
    }

    @Test
    fun audioTrackBufferSizingTightensDesktopTo30Ms80MsAnd15MsStartThresholdWhileKeepingSpeechSafe() {
        // 1. Live 24kHz mono speech preserves safe 80ms floor / 160ms cap without doubling huge BT A2DP minBuf.
        val a2dpMinBuf = 15_424
        val a2dpBuf = VelaAudioPlayer.computeLowLatencyBufferSize(a2dpMinBuf, sampleRate = 24_000, channels = 1)
        assertEquals("Huge A2DP minBuf must not be doubled", a2dpMinBuf, a2dpBuf)

        // Low-latency speaker minBuf (2,400 B = 50ms @ 24kHz mono) doubles cleanly to 4,800 B (100ms).
        val speakerSpeechBuf = VelaAudioPlayer.computeLowLatencyBufferSize(2_400, sampleRate = 24_000, channels = 1)
        assertEquals(4_800, speakerSpeechBuf)

        // 2. Desktop 48kHz stereo tightened to 30ms floor (5,760 B) and 80ms cap (15,360 B)!
        val tinyDesktopBuf = VelaAudioPlayer.computeLowLatencyBufferSize(1_920, sampleRate = 48_000, channels = 2)
        assertEquals("Desktop AudioTrack floor must be 30ms (5,760 B @ 48kHz stereo)", 5_760, tinyDesktopBuf)
        val largeDesktopBuf = VelaAudioPlayer.computeLowLatencyBufferSize(11_520, sampleRate = 48_000, channels = 2)
        assertEquals("Desktop AudioTrack cap must be 80ms (15,360 B @ 48kHz stereo)", 15_360, largeDesktopBuf)
        val desktopA2dpMinBuf = 30_720
        assertEquals(
            "Desktop A2DP minBuf >= 80ms must not be doubled",
            desktopA2dpMinBuf,
            VelaAudioPlayer.computeLowLatencyBufferSize(desktopA2dpMinBuf, sampleRate = 48_000, channels = 2)
        )

        // 3. Start threshold tightened to 15ms (360 frames @ 24kHz, 720 frames @ 48kHz)!
        assertEquals(360, VelaAudioPlayer.computeStartThresholdFrames(bufferSizeInFrames = 15_424, sampleRate = 24_000))
        assertEquals(720, VelaAudioPlayer.computeStartThresholdFrames(bufferSizeInFrames = 7_688, sampleRate = 48_000))
        assertEquals(240, VelaAudioPlayer.computeStartThresholdFrames(bufferSizeInFrames = 240, sampleRate = 24_000))

        // Route switch (BT A2DP 15,424B -> Speaker 4,800B) triggers clean AudioTrack reconfiguration.
        assertTrue(VelaAudioPlayer.shouldReconfigureForRouteBuffer(15_424, 4_800))
        assertTrue(VelaAudioPlayer.shouldReconfigureForRouteBuffer(4_800, 15_424))
        assertFalse(VelaAudioPlayer.shouldReconfigureForRouteBuffer(4_800, 4_800))
        assertFalse(VelaAudioPlayer.shouldReconfigureForRouteBuffer(4_800, 5_200))
    }

    @Test
    fun live24kMonoSpeechBypassesNativeAaudioAt1xAndSpeedSwitchAvoidsZombie48kAudioTrack() {
        var nativeOpenCount = 0
        var nativeCloseCount = 0
        val fakeBridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long {
                nativeOpenCount += 1
                return 200L + nativeOpenCount
            }

            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = count
            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun close(handle: Long) {
                nativeCloseCount += 1
            }
        }

        val fallbackConfigured = CopyOnWriteArrayList<Pair<Int, Int>>()
        val fakeFallback = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean {
                fallbackConfigured += (sampleRate to channels)
                return true
            }

            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean = true
            override fun pauseAndFlush() {}
            override fun release() {}
        }

        val sink = AaudioPcmSink(bridge = fakeBridge, fallbackSink = fakeFallback, sleepMs = {})

        // 1. Live 24kHz mono speech at default 1.0x routes straight to speech-tuned AudioTrack (never AAudio!)
        assertTrue(sink.configure(24_000, 1))
        assertFalse(sink.isUsingNativeAaudio)
        assertTrue(sink.isUsingFallback)
        assertEquals(0, nativeOpenCount)
        assertEquals(listOf(24_000 to 1), fallbackConfigured)

        // 2. Desktop 48kHz stereo at 1.0x uses native AAudio
        assertTrue(sink.configure(48_000, 2))
        assertTrue(sink.isUsingNativeAaudio)
        assertEquals(1, nativeOpenCount)

        // 3. Speed changes to 1.14x before 24kHz Live frames arrive -> closes native AAudio WITHOUT creating a zombie 48kHz AudioTrack!
        fallbackConfigured.clear()
        sink.setPlaybackSpeed(1.14f)
        assertEquals(1, nativeCloseCount)
        assertTrue("Must not eagerly spawn a 48kHz zombie AudioTrack on setPlaybackSpeed", fallbackConfigured.isEmpty())

        // 4. First 24kHz mono Live frame configures AudioTrack directly as (24000, 1)
        assertTrue(sink.configure(24_000, 1))
        assertEquals(listOf(24_000 to 1), fallbackConfigured)
        assertEquals(1, nativeOpenCount)
        sink.release()
    }

    @Test
    fun aaudioPcmSinkRetriesTransientFullRingAndTracksPersistentDropsWithoutTeardown() {
        val writeAttempts = AtomicInteger(0)
        var failForever = false
        val sleepCalls = AtomicInteger(0)

        val bridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long = 900L
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int {
                val attempt = writeAttempts.incrementAndGet()
                return if (failForever || attempt <= 2) 0 else count
            }

            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun close(handle: Long) {}
        }

        val sink = AaudioPcmSink(
            bridge = bridge,
            sleepMs = { sleepCalls.incrementAndGet() }
        )
        assertTrue(sink.configure(48_000, 2))

        // Transient full ring: returns 0 twice, succeeds on 3rd try with zero drops
        val pcm = ByteArray(64) { 0x05 }
        assertTrue(sink.writePcm(pcm, pcm.size))
        assertEquals(3, writeAttempts.get())
        assertEquals(2, sleepCalls.get())
        assertEquals(0L, sink.fullRingDrops)
        assertTrue(sink.isUsingNativeAaudio)

        // Persistent full ring: exhausts MAX_FULL_RING_RETRIES and counts drop without tearing down native stream
        failForever = true
        writeAttempts.set(0)
        sleepCalls.set(0)
        assertTrue(sink.writePcm(pcm, pcm.size))
        assertEquals(AaudioPcmSink.MAX_FULL_RING_RETRIES + 1, writeAttempts.get())
        assertEquals(AaudioPcmSink.MAX_FULL_RING_RETRIES, sleepCalls.get())
        assertEquals(1L, sink.fullRingDrops)
        assertTrue(sink.isUsingNativeAaudio)
        sink.release()
    }

    @Test
    fun liveSpeechIdleDrainsAndStopsCleanlyBetweenTurnsWithoutFlushing() {
        val wroteFirst = CountDownLatch(1)
        val postWriteClockRead = CountDownLatch(1)
        val drainStopCalled = CountDownLatch(1)
        val drainStops = AtomicInteger(0)
        val pauseFlushes = AtomicInteger(0)

        val sink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
                wroteFirst.countDown()
                return true
            }

            override fun drainAndStop() {
                drainStops.incrementAndGet()
                drainStopCalled.countDown()
            }

            override fun pauseAndFlush() {
                pauseFlushes.incrementAndGet()
            }

            override fun release() {}
        }

        val nowMs = AtomicLong(1_000L)
        val player = VelaAudioPlayer(
            initialMuted = false,
            pcmSink = sink,
            clockMs = {
                val t = nowMs.get()
                if (wroteFirst.count == 0L) {
                    // Signals strictly after writePcmLocked() has captured t = 1_000L for lastSpeechWriteAtMs.
                    postWriteClockRead.countDown()
                }
                t
            }
        )
        try {
            val chunk40ms = ByteArray(1_920) { 0x33 }
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = chunk40ms)
            assertTrue("24kHz mono 40ms chunk must play immediately", wroteFirst.await(2, TimeUnit.SECONDS))
            assertTrue("writePcmLocked must record lastSpeechWriteAtMs before clock advances", postWriteClockRead.await(2, TimeUnit.SECONDS))

            // Advance clock past SPEECH_IDLE_DRAIN_STOP_MS (200ms) -> drainAndStop() fires cleanly once
            assertEquals(200L, VelaAudioPlayer.SPEECH_IDLE_DRAIN_STOP_MS)
            nowMs.set(1_250L)
            assertTrue("Speech idle must call drainAndStop() at 200ms before AudioFlinger underrun timeout", drainStopCalled.await(2, TimeUnit.SECONDS))
            assertEquals(1, drainStops.get())
            assertEquals(0, pauseFlushes.get())
        } finally {
            player.release()
        }
    }

    @Test
    fun drainTurnSpeechPlaysQueuedTailPacketsAndStopsImmediatelyWithoutIdleWait() {
        val writtenTags = CopyOnWriteArrayList<Int>()
        val drainStopEvents = CopyOnWriteArrayList<Int>()
        val firstDrainLatch = CountDownLatch(1)
        val secondDrainLatch = CountDownLatch(1)
        val secondTurnWrote = CountDownLatch(1)
        val pauseFlushes = AtomicInteger(0)

        val sink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
                val tag = pcmBytes[size - 1].toInt() and 0xFF
                writtenTags += tag
                if (tag == 0x22) {
                    secondTurnWrote.countDown()
                }
                return true
            }

            override fun drainAndStop() {
                drainStopEvents += writtenTags.size
                if (drainStopEvents.size == 1) {
                    firstDrainLatch.countDown()
                } else if (drainStopEvents.size == 2) {
                    secondDrainLatch.countDown()
                }
            }

            override fun pauseAndFlush() {
                pauseFlushes.incrementAndGet()
            }

            override fun release() {}
        }

        // Fixed synthetic clock (NEVER advances past 200ms idle threshold!) proves drainTurnSpeech()
        // drains strictly on explicit turn_complete rather than waiting for idle starvation.
        val fixedNowMs = AtomicLong(1_000L)
        val player = VelaAudioPlayer(initialMuted = false, pcmSink = sink, clockMs = { fixedNowMs.get() })
        try {
            val pkt1 = ByteArray(1_920) { 0x11 } // 40ms @ 24kHz mono
            val pkt2 = ByteArray(1_920) { 0x12 }
            val pkt3 = ByteArray(960) { 0x13 }  // 20ms tail chunk

            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = pkt1)
            player.enqueueFrame(seq = 2, ptsUs = 40_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = pkt2)
            player.enqueueFrame(seq = 3, ptsUs = 80_000L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = pkt3)
            player.drainTurnSpeech()

            assertTrue("drainTurnSpeech() must call drainAndStop() immediately once queued packets finish", firstDrainLatch.await(2, TimeUnit.SECONDS))
            assertEquals("All 3 turn packets must play before drainAndStop()", listOf(0x11, 0x12, 0x13), writtenTags)
            assertEquals("drainAndStop() must fire strictly after all 3 packets", listOf(3), drainStopEvents)
            assertEquals(0, pauseFlushes.get())

            // Duplicate drainTurnSpeech() on already-drained turn is an idempotent no-op.
            player.drainTurnSpeech()

            // Next turn plays cleanly and drains again on its turn_complete.
            val turn2Pkt = ByteArray(960) { 0x22 } // single 20ms chunk (below 40ms prime, still forced out cleanly!)
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = turn2Pkt)
            player.drainTurnSpeech()

            assertTrue(secondTurnWrote.await(2, TimeUnit.SECONDS))
            assertTrue(secondDrainLatch.await(2, TimeUnit.SECONDS))
            assertEquals(listOf(0x11, 0x12, 0x13, 0x22), writtenTags)
            assertEquals(listOf(3, 4), drainStopEvents)
            assertEquals(0, pauseFlushes.get())
        } finally {
            player.release()
        }
    }

    @Test
    fun resetStreamPerformsSingleAsyncWriterFlushWithZeroCallerStallAndZeroRedundantFlushes() {
        val wroteFirst = CountDownLatch(1)
        val postWriteClockRead = CountDownLatch(1)
        val flushedOnce = CountDownLatch(1)
        val postResetWrote = CountDownLatch(1)
        val pauseFlushes = AtomicInteger(0)
        val flushThreadNames = CopyOnWriteArrayList<String>()

        val sink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
                val tag = pcmBytes[size - 1].toInt() and 0xFF
                if (tag == 0x41) wroteFirst.countDown()
                if (tag == 0x42) postResetWrote.countDown()
                return true
            }

            override fun pauseAndFlush() {
                pauseFlushes.incrementAndGet()
                flushThreadNames += Thread.currentThread().name
                flushedOnce.countDown()
            }

            override fun release() {}
        }

        val nowMs = AtomicLong(1_000L)
        val callerThread = Thread.currentThread().name
        val player = VelaAudioPlayer(
            initialMuted = false,
            pcmSink = sink,
            clockMs = {
                val t = nowMs.get()
                if (wroteFirst.count == 0L) {
                    // Signals strictly after writePcmLocked() has cleared inBlockingWrite and set trackNeedsFlush.
                    postWriteClockRead.countDown()
                }
                t
            }
        )
        try {
            val chunkA = ByteArray(1_920) { 0x41 }
            val chunkB = ByteArray(1_920) { 0x42 }
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = chunkA)
            assertTrue(wroteFirst.await(2, TimeUnit.SECONDS))
            assertTrue("writePcmLocked must finish before calling resetStream()", postWriteClockRead.await(2, TimeUnit.SECONDS))

            player.resetStream()
            // Never blocks caller/UI thread with synchronous pauseAndFlush()!
            assertFalse("resetStream() must never call pauseAndFlush() on caller/UI thread", flushThreadNames.contains(callerThread))
            assertTrue("Audio writer thread must perform the single async pauseAndFlush()", flushedOnce.await(2, TimeUnit.SECONDS))
            assertEquals(listOf("vela-audio-player"), flushThreadNames)

            // Redundant resetStream() calls while already flushed/idle must NOT trigger extra flushes!
            player.resetStream()
            player.resetStream()

            // Enqueue next generation frames -> must NOT trigger a second generation-change flush!
            nowMs.set(1_050L)
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = chunkB)
            assertTrue(postResetWrote.await(2, TimeUnit.SECONDS))
            assertEquals("Active reset + idle resets + new generation must total exactly 1 flush", 1, pauseFlushes.get())
        } finally {
            player.release()
        }
    }

    @Test
    fun resetStreamDuringInFlightWriteStillFlushesOnceWhenUnblockRunsAfterWriteExits() {
        val enteredWrite = CountDownLatch(1)
        val allowWriteReturn = CountDownLatch(1)
        val unblockDispatched = CountDownLatch(1)
        val flushedOnce = CountDownLatch(1)
        val postResetWrote = CountDownLatch(1)
        val pauseFlushes = AtomicInteger(0)
        val flushThreadNames = CopyOnWriteArrayList<String>()
        val capturedUnblockTasks = CopyOnWriteArrayList<Runnable>()

        val sink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
                val tag = pcmBytes[size - 1].toInt() and 0xFF
                if (tag == 0x51) {
                    enteredWrite.countDown()
                    assertTrue("writePcm should be released by test", allowWriteReturn.await(2, TimeUnit.SECONDS))
                } else if (tag == 0x52) {
                    postResetWrote.countDown()
                }
                return true
            }

            override fun pauseAndFlush() {
                pauseFlushes.incrementAndGet()
                flushThreadNames += Thread.currentThread().name
                flushedOnce.countDown()
            }

            override fun release() {}
        }

        val nowMs = AtomicLong(1_000L)
        val player = VelaAudioPlayer(
            initialMuted = false,
            pcmSink = sink,
            clockMs = { nowMs.get() },
            unblockExecutor = { task ->
                capturedUnblockTasks += task
                unblockDispatched.countDown()
            }
        )
        try {
            val chunkA = ByteArray(1_920) { 0x51 }
            val chunkB = ByteArray(1_920) { 0x52 }
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = chunkA)
            assertTrue("Audio writer must enter writePcm()", enteredWrite.await(2, TimeUnit.SECONDS))

            // Fire barge-in resetStream() while writePcm() is in flight (streamGeneration bumps writeGen -> writeGen + 1).
            // The custom unblockExecutor defers execution so inBlockingWrite transitions to false BEFORE unblock runs.
            player.resetStream()
            assertTrue("resetStream() must enqueue unblock task while inBlockingWrite is true", unblockDispatched.await(2, TimeUnit.SECONDS))

            // Let writePcm() return true; writePcmLocked must still mark trackNeedsFlush = true even though
            // streamGeneration changed mid-write, so the writer thread flushes the just-written PCM once.
            allowWriteReturn.countDown()
            assertTrue(
                "Writer thread must still perform pauseAndFlush() when streamGeneration bumped during writePcm()",
                flushedOnce.await(2, TimeUnit.SECONDS)
            )

            // Now run the delayed unblock task after inBlockingWrite is false -> must be a no-op (zero double flush).
            capturedUnblockTasks.forEach { it.run() }

            // Subsequent generation plays cleanly without any extra flush.
            nowMs.set(1_050L)
            player.enqueueFrame(seq = 1, ptsUs = 0L, sampleRate = 24_000, channels = 1, codec = VelaAudioPlayer.CODEC_PCM16, payload = chunkB)
            assertTrue(postResetWrote.await(2, TimeUnit.SECONDS))
            assertEquals("Concurrent barge-in during writePcm must execute exactly 1 pauseAndFlush()", 1, pauseFlushes.get())
            assertEquals(listOf("vela-audio-player"), flushThreadNames)
        } finally {
            allowWriteReturn.countDown()
            player.release()
        }
    }

    @Test
    fun speechFormatUsesContentTypeSpeechWhileDesktopUsesUnknown() {
        assertEquals(AudioAttributes.CONTENT_TYPE_SPEECH, VelaAudioPlayer.resolveAudioContentType(24_000, 1))
        assertEquals(AudioAttributes.CONTENT_TYPE_SPEECH, VelaAudioPlayer.resolveAudioContentType(16_000, 1))
        assertEquals(AudioAttributes.CONTENT_TYPE_UNKNOWN, VelaAudioPlayer.resolveAudioContentType(48_000, 2))
    }
}
