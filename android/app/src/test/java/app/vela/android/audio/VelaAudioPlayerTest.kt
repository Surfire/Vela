package app.vela.android.audio

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class VelaAudioPlayerTest {

    @Test
    fun buildsExactRfc7845OpusHeadCsd0For48kStereo() {
        val csd0 = VelaAudioPlayer.buildOpusHeadCsd0(
            sampleRate = 48_000,
            channels = 2,
            preSkipSamples = 312,
            outputGain = 0
        )
        assertEquals(19, csd0.size)

        // Exact 8-byte ASCII magic "OpusHead"
        val magic = String(csd0, 0, 8, Charsets.US_ASCII)
        assertEquals("OpusHead", magic)

        // Version = 1, Channels = 2
        assertEquals(1, csd0[8].toInt() and 0xFF)
        assertEquals(2, csd0[9].toInt() and 0xFF)

        val buf = ByteBuffer.wrap(csd0).order(ByteOrder.LITTLE_ENDIAN)
        buf.position(10)
        // Pre-skip u16 LE = 312
        assertEquals(312, buf.short.toInt() and 0xFFFF)
        // Input sample rate u32 LE = 48000 (0x0000BB80 -> 80 BB 00 00)
        assertEquals(48_000, buf.int)
        assertArrayEquals(
            byteArrayOf(0x80.toByte(), 0xBB.toByte(), 0x00, 0x00),
            csd0.copyOfRange(12, 16)
        )
        // Output gain i16 LE = 0
        assertEquals(0, buf.short.toInt())
        // Channel mapping family = 0
        assertEquals(0, csd0[18].toInt() and 0xFF)
    }

    @Test
    fun buildsCsd1PreSkipAndCsd2SeekPrerollLittleEndian8Bytes() {
        val csd1 = VelaAudioPlayer.buildOpusPreSkipCsd1(preSkipSamples = 312)
        assertEquals(8, csd1.size)
        val preSkipNs = ByteBuffer.wrap(csd1).order(ByteOrder.LITTLE_ENDIAN).long
        assertEquals(6_500_000L, preSkipNs)

        val csd2 = VelaAudioPlayer.buildOpusSeekPrerollCsd2()
        assertEquals(8, csd2.size)
        val prerollNs = ByteBuffer.wrap(csd2).order(ByteOrder.LITTLE_ENDIAN).long
        assertEquals(80_000_000L, prerollNs)
    }

    @Test
    fun computesFrameAlignedLowLatencyBufferSize() {
        val minBuf = 3_840
        val size = VelaAudioPlayer.computeLowLatencyBufferSize(
            minBufferBytes = minBuf,
            sampleRate = 48_000,
            channels = 2
        )
        assertTrue("Buffer must be at least 2x minBufferSize", size >= minBuf * 2)
        assertEquals("Stereo PCM16 buffer must align to 4-byte frame", 0, size % 4)
    }

    @Test
    fun setMutedToggleIsLockFreeAndUpdatesStateImmediately() {
        val player = VelaAudioPlayer(initialMuted = false)
        assertEquals(false, player.isMuted())
        player.setMuted(true)
        assertEquals(true, player.isMuted())
        player.setMuted(false)
        assertEquals(false, player.isMuted())
        player.release()
    }

    @Test
    fun jitterBufferReordersOutOfOrderPacketsDropsDuplicatesAndClampsDelayTo12To35Ms() {
        val jb = AudioJitterBuffer()
        assertTrue(jb.targetDelayMs in 12..35)
        assertEquals(AudioJitterBuffer.DEFAULT_TARGET_DELAY_MS, jb.targetDelayMs)
        assertEquals(15, AudioJitterBuffer.DEFAULT_TARGET_DELAY_MS)
        assertEquals(5, AudioJitterBuffer.MAX_BUFFERED_PACKETS)

        fun pkt(seq: Int, ptsMs: Long, durationMs: Int = 20): AudioPacket = AudioPacket(
            seq = seq,
            ptsUs = ptsMs * 1_000L,
            sampleRate = 48_000,
            channels = 2,
            codec = VelaAudioPlayer.CODEC_OPUS,
            payload = byteArrayOf(seq.toByte()),
            durationMs = durationMs
        )

        // Arrival order: 2, 1, 3 (each 10ms) -> waits until 15ms target is buffered, then emits 1, 2, 3 in order!
        jb.offer(pkt(2, 20L, durationMs = 10), nowMs = 100L)
        assertTrue(jb.pollNext(nowMs = 105L) is AudioPlayoutStep.Wait)

        jb.offer(pkt(1, 10L, durationMs = 10), nowMs = 108L)
        jb.offer(pkt(3, 30L, durationMs = 10), nowMs = 112L)

        val step1 = jb.pollNext(nowMs = 115L)
        assertTrue(step1 is AudioPlayoutStep.Play)
        assertEquals(1, (step1 as AudioPlayoutStep.Play).packet.seq)

        // Late duplicate of seq=1 must be dropped silently
        jb.offer(pkt(1, 10L, durationMs = 10), nowMs = 116L)

        val step2 = jb.pollNext(nowMs = 116L)
        assertTrue(step2 is AudioPlayoutStep.Play)
        assertEquals(2, (step2 as AudioPlayoutStep.Play).packet.seq)

        val step3 = jb.pollNext(nowMs = 117L)
        assertTrue(step3 is AudioPlayoutStep.Play)
        assertEquals(3, (step3 as AudioPlayoutStep.Play).packet.seq)

        // Heavy network jitter must adapt targetDelayMs upward but stay strictly clamped to [12, 35]ms
        var t = 200L
        for (s in 4..40) {
            t += if (s % 2 == 0) 2L else 55L
            jb.offer(pkt(s, s * 20L), nowMs = t)
            assertTrue("Target delay must remain within 12..35ms, got ${jb.targetDelayMs}", jb.targetDelayMs in 12..35)
        }
        assertEquals(35, jb.targetDelayMs)
    }

    @Test
    fun jitterBufferActiveCatchUpHeadTrimsDesktopBurstWithoutTouchingLiveSpeech() {
        // 1. Desktop 48kHz stereo: once primed, a burst exceeding targetDelayMs + 40ms must actively
        //    head-trim oldest packets back down to <= targetDelayMs (or 1 freshest packet) and advance nextExpectedSeq.
        val desktopJb = AudioJitterBuffer()
        fun desktopPkt(seq: Int): AudioPacket = AudioPacket(
            seq = seq,
            ptsUs = seq * 20_000L,
            sampleRate = 48_000,
            channels = 2,
            codec = VelaAudioPlayer.CODEC_OPUS,
            payload = byteArrayOf(seq.toByte()),
            durationMs = 20
        )

        desktopJb.offer(desktopPkt(1), nowMs = 0L)
        assertEquals(1, (desktopJb.pollNext(nowMs = 20L) as AudioPlayoutStep.Play).packet.seq)

        // Simulate Wi-Fi stall releasing a 4-packet (80ms) burst when targetDelayMs is 12..15ms (> target + 40ms)
        desktopJb.offer(desktopPkt(2), nowMs = 80L)
        desktopJb.offer(desktopPkt(3), nowMs = 81L)
        desktopJb.offer(desktopPkt(4), nowMs = 82L)
        desktopJb.offer(desktopPkt(5), nowMs = 83L)

        // Active catch-up trim must have dropped stale head packets so only the freshest packet(s) remain!
        assertTrue("Desktop burst must be catch-up trimmed to <= 2 packets, got ${desktopJb.size}", desktopJb.size <= 2)
        val freshest = desktopJb.pollNext(nowMs = 84L) as AudioPlayoutStep.Play
        assertTrue("Catch-up trim must advance cleanly to freshest sequence (>= 4), got ${freshest.packet.seq}", freshest.packet.seq >= 4)

        // 2. Live TTS 24kHz mono: even AFTER priming, large multi-packet bursts must NEVER be catch-up trimmed!
        val speechJb = AudioJitterBuffer()
        val chunk40ms = ByteArray(1_920) { 0x11 }
        fun speechPkt(seq: Int): AudioPacket = AudioPacket(
            seq = seq,
            ptsUs = (seq - 1) * 40_000L,
            sampleRate = 24_000,
            channels = 1,
            codec = VelaAudioPlayer.CODEC_PCM16,
            payload = chunk40ms,
            durationMs = 40
        )

        speechJb.offer(speechPkt(1), nowMs = 0L)
        assertEquals(1, (speechJb.pollNext(nowMs = 40L) as AudioPlayoutStep.Play).packet.seq)

        for (seq in 2..20) {
            speechJb.offer(speechPkt(seq), nowMs = 40L + seq * 2L)
        }
        assertEquals("Live 24kHz mono speech must NEVER be catch-up trimmed after priming", 19, speechJb.size)
        val speechPlayed = mutableListOf<Int>()
        while (true) {
            val step = speechJb.pollNext(nowMs = 100L)
            if (step is AudioPlayoutStep.Play) speechPlayed += step.packet.seq else break
        }
        assertEquals((2..20).toList(), speechPlayed)
    }

    @Test
    fun jitterBufferNeverDropsOrFalselyConceals20MsStreamUnderNonBlockingPollingAndWifiJitter() {
        // Regression test for real non-blocking AAudio playout:
        // 20ms packets arrive with realistic Wi-Fi jitter (+/- 15ms) while the audio worker loop
        // polls every 1ms (emptying the queue immediately into the hardware ring).
        // Zero packets may be dropped and zero fake PLC frames may be synthesized!
        val jb = AudioJitterBuffer()
        val jitterDeltas = longArrayOf(20, 24, 16, 29, 11, 22, 18, 33, 7, 21, 25, 15, 20, 27, 13)
        val played = mutableListOf<Int>()
        var conceals = 0

        var nextArrivalMs = 0L
        var nextSeq = 1
        val totalPackets = 120

        var nowMs = 0L
        while (played.size < totalPackets && nowMs < 5_000L) {
            while (nextSeq <= totalPackets && nowMs >= nextArrivalMs) {
                jb.offer(
                    AudioPacket(
                        seq = nextSeq,
                        ptsUs = nextSeq * 20_000L,
                        sampleRate = 48_000,
                        channels = 2,
                        codec = VelaAudioPlayer.CODEC_OPUS,
                        payload = byteArrayOf((nextSeq and 0xFF).toByte())
                    ),
                    nowMs = nowMs
                )
                nextArrivalMs += jitterDeltas[(nextSeq - 1) % jitterDeltas.size]
                nextSeq += 1
            }

            // Drain immediately (simulating non-blocking AAudio ring write)
            loop@ while (true) {
                when (val step = jb.pollNext(nowMs)) {
                    is AudioPlayoutStep.Play -> played.add(step.packet.seq)
                    is AudioPlayoutStep.Conceal -> {
                        conceals += 1
                        break@loop
                    }
                    is AudioPlayoutStep.Wait -> break@loop
                }
            }
            nowMs += 1L
        }

        assertEquals("Zero fake PLC frames allowed on continuous jittery stream", 0, conceals)
        assertEquals("Every single 20ms packet must play in exact order without drops", (1..totalPackets).toList(), played)
    }

    @Test
    fun jitterBufferEmitsConcealOnMissingSequenceAndResyncsOnLargeGap() {
        val jb = AudioJitterBuffer()
        fun pkt(seq: Int): AudioPacket = AudioPacket(
            seq = seq,
            ptsUs = seq * 20_000L,
            sampleRate = 48_000,
            channels = 2,
            codec = VelaAudioPlayer.CODEC_OPUS,
            payload = byteArrayOf(1, 2),
            durationMs = 20
        )

        // Prime and play seq 10, 11 cleanly, then skip 12 and deliver 13
        jb.offer(pkt(10), nowMs = 0L)
        assertEquals(10, (jb.pollNext(20L) as AudioPlayoutStep.Play).packet.seq)
        jb.offer(pkt(11), nowMs = 20L)
        assertEquals(11, (jb.pollNext(40L) as AudioPlayoutStep.Play).packet.seq)
        jb.offer(pkt(13), nowMs = 60L)

        // seq 12 is missing while 13 is buffered (20ms < 2x targetDelayMs) -> wait briefly for out-of-order arrival,
        // then conceal seq 12 once gapAllowMs elapses and continue with 13, 14!
        assertTrue(jb.pollNext(60L) is AudioPlayoutStep.Wait)
        jb.offer(pkt(14), nowMs = 80L)
        val conceal = jb.pollNext(160L)
        assertTrue("Missing packet should trigger PLC concealment after wait, got $conceal", conceal is AudioPlayoutStep.Conceal)
        assertEquals(12, (conceal as AudioPlayoutStep.Conceal).missingSeq)
        assertEquals(13, (jb.pollNext(161L) as AudioPlayoutStep.Play).packet.seq)
        assertEquals(14, (jb.pollNext(162L) as AudioPlayoutStep.Play).packet.seq)

        // Large jump (seq 15..24 lost -> seq 25 arrives) must resync directly without infinite PLC
        jb.offer(pkt(25), nowMs = 260L)
        val resync = jb.pollNext(260L)
        assertTrue(resync is AudioPlayoutStep.Play)
        assertEquals(25, (resync as AudioPlayoutStep.Play).packet.seq)
    }

    @Test
    fun jitterBufferHandles32BitSequenceWraparoundCleanly() {
        val jb = AudioJitterBuffer()
        fun pkt(seq: Int, ptsMs: Long): AudioPacket = AudioPacket(
            seq = seq,
            ptsUs = ptsMs * 1_000L,
            sampleRate = 48_000,
            channels = 2,
            codec = VelaAudioPlayer.CODEC_OPUS,
            payload = byteArrayOf(7),
            durationMs = 20
        )
        val s0 = Int.MAX_VALUE - 1
        val s1 = Int.MAX_VALUE
        val s2 = Int.MIN_VALUE // Int.MAX_VALUE + 1 wraps to Int.MIN_VALUE
        jb.offer(pkt(s1, 40L), nowMs = 20L)
        jb.offer(pkt(s0, 20L), nowMs = 22L)
        jb.offer(pkt(s2, 60L), nowMs = 40L)

        assertEquals(s0, (jb.pollNext(60L) as AudioPlayoutStep.Play).packet.seq)
        assertEquals(s1, (jb.pollNext(61L) as AudioPlayoutStep.Play).packet.seq)
        assertEquals(s2, (jb.pollNext(62L) as AudioPlayoutStep.Play).packet.seq)
    }

    @Test
    fun pcmConcealerAttenuatesSmoothlyAndFadesInOnRecovery() {
        val concealer = AudioPcmConcealer()
        val sampleRate = 48_000
        val channels = 2
        val samples = 480 // 10ms @ 48kHz
        val goodFrame = ByteArray(samples * channels * 2)
        val bb = ByteBuffer.wrap(goodFrame).order(ByteOrder.LITTLE_ENDIAN)
        repeat(samples * channels) { bb.putShort(20_000) }

        concealer.onGoodPcmFrame(goodFrame, goodFrame.size, sampleRate, channels)

        val (plc1, len1) = concealer.generateConcealmentFrame(sampleRate, channels, durationMs = 10)
        assertEquals(goodFrame.size, len1)
        val plc1Start = ByteBuffer.wrap(plc1, 0, 2).order(ByteOrder.LITTLE_ENDIAN).short.toInt()
        val plc1End = ByteBuffer.wrap(plc1, len1 - 2, 2).order(ByteOrder.LITTLE_ENDIAN).short.toInt()
        assertTrue("First PLC frame must attenuate smoothly ($plc1Start -> $plc1End)", plc1Start in 10_000..16_000)
        assertTrue("PLC frame must decay toward its tail", plc1End < plc1Start)

        val (plc2, _) = concealer.generateConcealmentFrame(sampleRate, channels, durationMs = 10)
        val plc2Start = ByteBuffer.wrap(plc2, 0, 2).order(ByteOrder.LITTLE_ENDIAN).short.toInt()
        assertTrue("Consecutive PLC frame must continue decaying", plc2Start < plc1Start)

        // Recovery good frame must apply linear fade-in on first sample (avoiding step click)
        val recovery = goodFrame.copyOf()
        concealer.onGoodPcmFrame(recovery, recovery.size, sampleRate, channels)
        val recoveredFirst = ByteBuffer.wrap(recovery, 0, 2).order(ByteOrder.LITTLE_ENDIAN).short.toInt()
        val recoveredTail = ByteBuffer.wrap(recovery, recovery.size - 2, 2).order(ByteOrder.LITTLE_ENDIAN).short.toInt()
        assertTrue("First recovery sample should ramp up smoothly ($recoveredFirst)", recoveredFirst < 1_000)
        assertEquals("Tail of recovery frame remains full scale", 20_000, recoveredTail)
    }

    @Test
    fun aaudioPcmSinkWritesNativeShortsAndFallsBackOnOpenOrWriteFailure() {
        var openReturn = 77L
        var writeReturn = 4
        var lastMuted: Boolean? = null
        var closedHandle = 0L
        var writtenShorts: ShortArray = ShortArray(0)

        val fakeNative = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long = openReturn
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int {
                writtenShorts = pcm.copyOf(count)
                return writeReturn
            }
            override fun setMuted(handle: Long, muted: Boolean) { lastMuted = muted }
            override fun close(handle: Long) { closedHandle = handle }
        }

        var fallbackConfigured = false
        var fallbackWrites = 0
        var fallbackReleased = false
        val fakeFallback = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean { fallbackConfigured = true; return true }
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean { fallbackWrites++; return true }
            override fun pauseAndFlush() {}
            override fun release() { fallbackReleased = true }
        }

        val sink = AaudioPcmSink(bridge = fakeNative, fallbackSink = fakeFallback)
        assertTrue(sink.configure(48_000, 2))
        assertTrue(sink.isUsingNativeAaudio)
        assertTrue(sink.ensurePlaying())
        assertEquals(null, lastMuted)

        // Two stereo frames (4 samples = 8 LE bytes): [1000, -1000, 2000, -2000]
        val pcm = ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN)
            .putShort(1000).putShort(-1000).putShort(2000).putShort(-2000).array()
        assertTrue(sink.writePcm(pcm, pcm.size))
        assertArrayEquals(shortArrayOf(1000, -1000, 2000, -2000), writtenShorts)
        assertEquals(0, fallbackWrites)

        sink.pauseAndFlush()
        assertEquals(true, lastMuted)
        assertTrue(sink.ensurePlaying())
        assertEquals(false, lastMuted)

        // Simulate AAudio mid-stream disconnect (nativeWritePcm16 returns -1) -> must close native & fallback!
        writeReturn = -1
        assertTrue(sink.writePcm(pcm, pcm.size))
        assertEquals(77L, closedHandle)
        assertTrue(fallbackConfigured)
        assertEquals(1, fallbackWrites)
        assertEquals(false, sink.isUsingNativeAaudio)

        sink.release()
        assertTrue(fallbackReleased)

        // If nativeOpen fails (0L), configure falls back immediately to AudioTrackPcmSink
        openReturn = 0L
        fallbackConfigured = false
        val sink2 = AaudioPcmSink(bridge = fakeNative, fallbackSink = fakeFallback)
        assertTrue(sink2.configure(48_000, 2))
        assertEquals(false, sink2.isUsingNativeAaudio)
        assertTrue(fallbackConfigured)
    }

    @Test
    fun aaudioPcmSinkReopensOnceOnTransientDisconnectBeforeFallback() {
        var openCount = 0
        val closedHandles = mutableListOf<Long>()
        var writeCount = 0
        val fakeNative = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long {
                openCount += 1
                return if (openCount == 1) 101L else 202L
            }
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int {
                writeCount += 1
                // Simulate Bluetooth route disconnect on old handle 101L, succeeding on reopened 202L
                return if (handle == 101L) -1 else count
            }
            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun close(handle: Long) { closedHandles += handle }
        }

        var fallbackWrites = 0
        val fakeFallback = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean { fallbackWrites++; return true }
            override fun pauseAndFlush() {}
            override fun release() {}
        }

        val sink = AaudioPcmSink(bridge = fakeNative, fallbackSink = fakeFallback)
        assertTrue(sink.configure(48_000, 2))
        assertTrue(sink.isUsingNativeAaudio)

        val pcm = ByteArray(8)
        assertTrue(sink.writePcm(pcm, pcm.size))
        assertEquals("Old dead handle must be closed once", listOf(101L), closedHandles)
        assertEquals("Must reopen native AAudio once after disconnect", 2, openCount)
        assertEquals("Must retry write on reopened native handle", 2, writeCount)
        assertTrue("Reopened AAudio handle should remain active without AudioTrack fallback", sink.isUsingNativeAaudio)
        assertEquals(0, fallbackWrites)
    }

    @Test
    fun micFrameFramerEmitsExact20msChunksWithMonotonicPtsAndSeq() {
        val framer = VelaMicFrameFramer(sampleRate = 48_000, channels = 1, frameDurationMs = 20)
        assertEquals(960, framer.samplesPerFrame)
        assertEquals(1920, framer.bytesPerFrame)

        val emittedPts = mutableListOf<Long>()
        val emittedSizes = mutableListOf<Int>()
        val seqs = mutableListOf<Int>()

        // Irregular reads: 500 + 1500 + 1840 = 3840 bytes -> exactly two 1920B frames
        framer.feedPcm(ByteArray(500), 500) { frame, pts ->
            emittedSizes += frame.size; emittedPts += pts; seqs += framer.nextEncodedSeq()
        }
        assertEquals(0, emittedSizes.size)

        framer.feedPcm(ByteArray(1500), 1500) { frame, pts ->
            emittedSizes += frame.size; emittedPts += pts; seqs += framer.nextEncodedSeq()
        }
        assertEquals(1, emittedSizes.size)

        framer.feedPcm(ByteArray(1840), 1840) { frame, pts ->
            emittedSizes += frame.size; emittedPts += pts; seqs += framer.nextEncodedSeq()
        }
        assertEquals(listOf(1920, 1920), emittedSizes)
        assertEquals(listOf(0L, 20_000L), emittedPts)
        assertEquals(listOf(0, 1), seqs)
    }

    @Test
    fun releaseUnblocksBlockingAudioPcmSinkWithoutHwLockDeadlock() {
        val enteredWrite = CountDownLatch(1)
        val unblockedByPauseAndFlush = CountDownLatch(1)
        val pauseAndFlushCalled = AtomicBoolean(false)

        val blockingSink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
                enteredWrite.countDown()
                // Simulate native AudioTrack.write(..., WRITE_BLOCKING) which ignores Thread.interrupt()
                // and ONLY unblocks when pauseAndFlush() runs!
                val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
                while (System.nanoTime() < deadline) {
                    try {
                        if (unblockedByPauseAndFlush.await(200, TimeUnit.MILLISECONDS)) break
                    } catch (_: InterruptedException) {
                        // Native JNI AudioTrack.write does not unblock on Java Thread.interrupt().
                    }
                }
                return false
            }
            override fun pauseAndFlush() {
                pauseAndFlushCalled.set(true)
                unblockedByPauseAndFlush.countDown()
            }
            override fun release() {}
        }

        val fakeNowMs = AtomicLong(0L)
        val player = VelaAudioPlayer(
            initialMuted = false,
            pcmSink = blockingSink,
            clockMs = { fakeNowMs.get() }
        )

        // Feed 3 x 20ms PCM16 packets (60ms >= 40ms prime target) so worker enters blocking writePcm
        val pcm20ms = ByteArray(48_000 * 2 * 2 / 50) { 0x10 }
        player.enqueueFrame(seq = 1, ptsUs = 20_000L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_PCM16, payload = pcm20ms)
        fakeNowMs.addAndGet(20L)
        player.enqueueFrame(seq = 2, ptsUs = 40_000L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_PCM16, payload = pcm20ms)
        fakeNowMs.addAndGet(25L)
        player.enqueueFrame(seq = 3, ptsUs = 60_000L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_PCM16, payload = pcm20ms)

        assertTrue("Worker should enter blocking writePcm()", enteredWrite.await(2, TimeUnit.SECONDS))

        // Calling release() from "UI thread" MUST call pauseAndFlush() BEFORE hwLock and return promptly!
        val releaseFinished = CountDownLatch(1)
        val uiThread = Thread {
            player.release()
            releaseFinished.countDown()
        }
        uiThread.start()
        assertTrue(
            "VelaAudioPlayer.release() must not deadlock on hwLock when writePcm() is blocking",
            releaseFinished.await(1_000L, TimeUnit.MILLISECONDS)
        )
        assertTrue("pauseAndFlush() must have been called to unblock writePcm()", pauseAndFlushCalled.get())
    }

    @Test
    fun jitterBufferResetsOnBackwardPtsDiscontinuityBelowSeq96() {
        val jb = AudioJitterBuffer()
        fun pkt(seq: Int, ptsMs: Long): AudioPacket = AudioPacket(
            seq = seq,
            ptsUs = ptsMs * 1_000L,
            sampleRate = 48_000,
            channels = 2,
            codec = VelaAudioPlayer.CODEC_OPUS,
            payload = byteArrayOf(seq.toByte()),
            durationMs = 20
        )

        // Play Host A / WASAPI stream up to seq 40 (well below maxPackets * 4 == 96)
        var t = 0L
        for (s in 1..40) {
            jb.offer(pkt(s, s * 20L), nowMs = t)
            t += 20L
        }
        while (true) {
            val step = jb.pollNext(t)
            if (step !is AudioPlayoutStep.Play) break
        }

        // Stream restarts at seq 1, pts 20ms (seqDiff = 40 <= 96, backward pts = 780ms > 80ms)
        jb.offer(pkt(1, 20L), nowMs = t + 20L)
        jb.offer(pkt(2, 40L), nowMs = t + 40L)
        jb.offer(pkt(3, 60L), nowMs = t + 60L)

        val step1 = jb.pollNext(t + 60L)
        assertTrue("Backward ptsUs restart below seq 96 must reset jitter buffer immediately, got $step1", step1 is AudioPlayoutStep.Play)
        assertEquals(1, (step1 as AudioPlayoutStep.Play).packet.seq)
        assertEquals(2, (jb.pollNext(t + 61L) as AudioPlayoutStep.Play).packet.seq)
        assertEquals(3, (jb.pollNext(t + 62L) as AudioPlayoutStep.Play).packet.seq)
    }

    @Test
    fun resetStreamPurgesHostAFramesAndPlaysHostBImmediatelyFromFrameZero() {
        val playedMarkers = CopyOnWriteArrayList<Int>()
        val hostBPlayed = CountDownLatch(2)
        val pauseFlushes = AtomicInteger(0)

        val sink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean {
                // Tag byte in sample 10 (after fade-in ramp) identifies Host A (0x11) vs Host B (0x55)
                if (size >= 40) {
                    val marker = pcmBytes[size - 1].toInt() and 0xFF
                    playedMarkers.add(marker)
                    if (marker == 0x55) {
                        hostBPlayed.countDown()
                    }
                }
                return true
            }
            override fun pauseAndFlush() { pauseFlushes.incrementAndGet() }
            override fun release() {}
        }

        val nowMs = AtomicLong(0L)
        val player = VelaAudioPlayer(initialMuted = false, pcmSink = sink, clockMs = { nowMs.get() })
        try {
            val hostAPcm = ByteArray(48_000 * 2 * 2 / 50) { 0x11 }
            val hostBPcm = ByteArray(48_000 * 2 * 2 / 50) { 0x55 }

            // Queue Host A frames (seq = 80..81, below prime threshold) then switch hosts via resetStream()
            player.enqueueFrame(seq = 80, ptsUs = 1_600_000L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_PCM16, payload = hostAPcm)
            player.resetStream()
            assertEquals("Unplayed track must not trigger redundant synchronous flush on resetStream()", 0, pauseFlushes.get())

            // Queue Host B frames starting at seq = 0, pts = 0
            nowMs.set(100L)
            player.enqueueFrame(seq = 0, ptsUs = 0L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_PCM16, payload = hostBPcm)
            nowMs.set(120L)
            player.enqueueFrame(seq = 1, ptsUs = 20_000L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_PCM16, payload = hostBPcm)
            nowMs.set(150L)
            player.enqueueFrame(seq = 2, ptsUs = 40_000L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_PCM16, payload = hostBPcm)

            assertTrue("Host B frames must play immediately after resetStream()", hostBPlayed.await(2, TimeUnit.SECONDS))
            assertFalse("Zero Host A residual frames may bleed after resetStream()", playedMarkers.contains(0x11))
            assertTrue(playedMarkers.contains(0x55))
        } finally {
            player.release()
        }
    }

    @Test
    fun aaudioPcmSinkRetriesRouteReopenAcrossTransientDisconnectsBeforeLatchingFallback() {
        val nowMs = AtomicLong(0L)
        var openAttempts = 0
        val fakeNative = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long {
                openAttempts += 1
                // Attempt 1: initial open (handle 10). Attempts 2 & 3: route switching (fail). Attempt 4: recovered (handle 40)!
                return when (openAttempts) {
                    1 -> 10L
                    2, 3 -> 0L
                    else -> 40L
                }
            }
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int {
                return if (handle == 10L) -1 else count
            }
            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun close(handle: Long) {}
        }

        var fallbackWrites = 0
        var fallbackReleased = 0
        val fakeFallback = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean { fallbackWrites++; return true }
            override fun pauseAndFlush() {}
            override fun release() { fallbackReleased++ }
        }

        val sink = AaudioPcmSink(
            bridge = fakeNative,
            fallbackSink = fakeFallback,
            clockMs = { nowMs.get() },
            maxRouteRetryAttempts = 4,
            routeRetryIntervalMs = 150L,
            routeRetryWindowMs = 1_000L
        )
        assertTrue(sink.configure(48_000, 2))
        assertTrue(sink.isUsingNativeAaudio)

        val pcm = ByteArray(16)
        // t=0: handle 10 disconnects (-1), immediate reopen attempt #2 fails -> bridges via AudioTrack (not permanently latched!)
        assertTrue(sink.writePcm(pcm, pcm.size))
        assertFalse(sink.isUsingNativeAaudio)
        assertFalse("Fallback must NOT permanently latch after first transient disconnect", sink.isFallbackLatched)
        assertEquals(1, fallbackWrites)

        // t=150: retry attempt #3 still fails during Bluetooth route stabilization -> stays bridged, not latched yet
        nowMs.set(150L)
        assertTrue(sink.writePcm(pcm, pcm.size))
        assertFalse(sink.isUsingNativeAaudio)
        assertFalse(sink.isFallbackLatched)
        assertEquals(2, fallbackWrites)

        // t=300: route stabilized -> retry attempt #4 succeeds -> re-promoted back to native AAudio!
        nowMs.set(300L)
        assertTrue(sink.writePcm(pcm, pcm.size))
        assertTrue("Sink must re-promote back to native AAudio once route stabilizes", sink.isUsingNativeAaudio)
        assertFalse(sink.isFallbackLatched)
        assertTrue(fallbackReleased >= 1)

        // Verify permanent latch when all retries fail across the bounded window
        val brokenNative = object : NativeAudioBridge {
            var opens = 0
            override fun open(sampleRate: Int, channels: Int): Long {
                opens += 1
                return if (opens == 1) 99L else 0L
            }
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = -1
            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun close(handle: Long) {}
        }
        val sinkLatch = AaudioPcmSink(
            bridge = brokenNative,
            fallbackSink = fakeFallback,
            clockMs = { nowMs.get() },
            maxRouteRetryAttempts = 3,
            routeRetryIntervalMs = 100L,
            routeRetryWindowMs = 500L
        )
        nowMs.set(1000L)
        assertTrue(sinkLatch.configure(48_000, 2))
        sinkLatch.writePcm(pcm, pcm.size) // attempt 1
        nowMs.set(1100L)
        sinkLatch.writePcm(pcm, pcm.size) // attempt 2
        nowMs.set(1200L)
        sinkLatch.writePcm(pcm, pcm.size) // attempt 3 -> latches fallback permanently
        assertTrue("Fallback must latch permanently after bounded retries exhaust", sinkLatch.isFallbackLatched)
        val opensAtLatch = brokenNative.opens
        nowMs.set(2000L)
        sinkLatch.writePcm(pcm, pcm.size)
        assertEquals("Latched fallback must not probe AAudio again", opensAtLatch, brokenNative.opens)
    }

    @Test
    fun micCaptureStopUnblocksBlockingReadOffCallerThreadAndReportsReadErrorAndBackpressure() {
        // 1. Non-blocking stop(): read() blocks until recorder.stop() is called on stopExecutor
        val enteredRead = CountDownLatch(1)
        val readUnblocked = CountDownLatch(1)
        val states = CopyOnWriteArrayList<Pair<Boolean, String?>>()
        val stopExec = Executors.newSingleThreadExecutor()
        try {
            val blockingBackend = object : MicCaptureBackend {
                override fun createAudioInput(sampleRate: Int): MicAudioInput = object : MicAudioInput {
                    override fun startRecording() {}
                    override fun read(buffer: ByteArray, offset: Int, size: Int): Int {
                        enteredRead.countDown()
                        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
                        while (System.nanoTime() < deadline) {
                            try {
                                if (readUnblocked.await(200, TimeUnit.MILLISECONDS)) break
                            } catch (_: InterruptedException) {
                                // Native AudioRecord.read does not unblock on Java Thread.interrupt().
                            }
                        }
                        return -3
                    }
                    override fun stop() { readUnblocked.countDown() }
                    override fun release() { readUnblocked.countDown() }
                }
                override fun createOpusEncoder(sampleRate: Int, channels: Int): MicOpusEncoder = object : MicOpusEncoder {
                    override fun encodeAndDrain(pcmFrame: ByteArray, ptsUs: Long, onEncoded: (Long, ByteArray) -> Unit) {}
                    override fun release() {}
                }
            }
            val mic = VelaMicCapture(
                onEncodedPacket = { _, _, _, _, _ -> true },
                onStateChanged = { active, err -> states.add(active to err) },
                backend = blockingBackend,
                stopExecutor = stopExec
            )
            assertTrue(mic.start())
            assertTrue(enteredRead.await(2, TimeUnit.SECONDS))

            val t0 = System.nanoTime()
            mic.stop()
            val elapsedMs = (System.nanoTime() - t0) / 1_000_000L
            assertTrue("VelaMicCapture.stop() must return promptly without 350ms UI join (took ${elapsedMs}ms)", elapsedMs < 200L)
            assertTrue(readUnblocked.await(2, TimeUnit.SECONDS))
            // Give capture thread a moment to finish finally and assert no duplicate false callbacks
            Thread.sleep(50L)
            assertEquals("Terminal onStateChanged(false, ...) must fire exactly once", 1, states.count { !it.first })

            // 2. read < 0 (ERROR_DEAD_OBJECT = -6) MUST set non-blank errorMessage so AudioMicControl(false) is emitted!
            val errorReceived = CountDownLatch(1)
            var deadMicError: String? = null
            val deadMicBackend = object : MicCaptureBackend {
                override fun createAudioInput(sampleRate: Int): MicAudioInput = object : MicAudioInput {
                    override fun startRecording() {}
                    override fun read(buffer: ByteArray, offset: Int, size: Int): Int = -6
                    override fun stop() {}
                    override fun release() {}
                }
                override fun createOpusEncoder(sampleRate: Int, channels: Int): MicOpusEncoder = object : MicOpusEncoder {
                    override fun encodeAndDrain(pcmFrame: ByteArray, ptsUs: Long, onEncoded: (Long, ByteArray) -> Unit) {}
                    override fun release() {}
                }
            }
            val deadMic = VelaMicCapture(
                onEncodedPacket = { _, _, _, _, _ -> true },
                onStateChanged = { active, err ->
                    if (!active && !err.isNullOrBlank()) {
                        deadMicError = err
                        errorReceived.countDown()
                    }
                },
                backend = deadMicBackend,
                stopExecutor = stopExec
            )
            deadMic.start()
            assertTrue("read < 0 must emit onStateChanged(false, nonBlankError)", errorReceived.await(2, TimeUnit.SECONDS))
            assertNotNull(deadMicError)

            // 3. Sustained onEncodedPacket == false backpressure stops capture cleanly with error
            val backpressureStopped = CountDownLatch(1)
            var backpressureError: String? = null
            val bpBackend = object : MicCaptureBackend {
                override fun createAudioInput(sampleRate: Int): MicAudioInput = object : MicAudioInput {
                    override fun startRecording() {}
                    override fun read(buffer: ByteArray, offset: Int, size: Int): Int {
                        buffer.fill(1, offset, offset + size)
                        return size
                    }
                    override fun stop() {}
                    override fun release() {}
                }
                override fun createOpusEncoder(sampleRate: Int, channels: Int): MicOpusEncoder = object : MicOpusEncoder {
                    override fun encodeAndDrain(pcmFrame: ByteArray, ptsUs: Long, onEncoded: (Long, ByteArray) -> Unit) {
                        onEncoded(ptsUs, byteArrayOf(0x01, 0x02, 0x03))
                    }
                    override fun release() {}
                }
            }
            val bpMic = VelaMicCapture(
                onEncodedPacket = { _, _, _, _, _ -> false },
                onStateChanged = { active, err ->
                    if (!active && !err.isNullOrBlank()) {
                        backpressureError = err
                        backpressureStopped.countDown()
                    }
                },
                backend = bpBackend,
                stopExecutor = stopExec,
                maxConsecutiveSendFailures = 3
            )
            bpMic.start()
            assertTrue("Sustained send backpressure must terminate mic with error", backpressureStopped.await(2, TimeUnit.SECONDS))
            assertNotNull(backpressureError)

            // 4. Racing stop() before startRecording() completes MUST drop stale onStateChanged(true)
            val enteredCreate = CountDownLatch(1)
            val releaseCreate = CountDownLatch(1)
            val raceActiveEmitted = AtomicBoolean(false)
            val raceDone = CountDownLatch(1)
            val racingBackend = object : MicCaptureBackend {
                override fun createAudioInput(sampleRate: Int): MicAudioInput {
                    enteredCreate.countDown()
                    val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2)
                    while (System.nanoTime() < deadline) {
                        try {
                            if (releaseCreate.await(100, TimeUnit.MILLISECONDS)) break
                        } catch (_: InterruptedException) {
                            // Native AudioRecord.<init> does not abort on Java Thread.interrupt().
                        }
                    }
                    return object : MicAudioInput {
                        override fun startRecording() {}
                        override fun read(buffer: ByteArray, offset: Int, size: Int): Int = -3
                        override fun stop() {}
                        override fun release() { raceDone.countDown() }
                    }
                }
                override fun createOpusEncoder(sampleRate: Int, channels: Int): MicOpusEncoder = object : MicOpusEncoder {
                    override fun encodeAndDrain(pcmFrame: ByteArray, ptsUs: Long, onEncoded: (Long, ByteArray) -> Unit) {}
                    override fun release() {}
                }
            }
            val raceMic = VelaMicCapture(
                onEncodedPacket = { _, _, _, _, _ -> true },
                onStateChanged = { active, _ -> if (active) raceActiveEmitted.set(true) },
                backend = racingBackend,
                stopExecutor = stopExec
            )
            raceMic.start()
            assertTrue(enteredCreate.await(2, TimeUnit.SECONDS))
            raceMic.stop()
            releaseCreate.countDown()
            assertTrue(raceDone.await(2, TimeUnit.SECONDS))
            assertFalse("Stale onStateChanged(true) after stop() must be dropped", raceActiveEmitted.get())
        } finally {
            stopExec.shutdownNow()
        }
    }

    @Test
    fun aaudioPcmSinkConcurrentPauseAndFlushVsEnsurePlayingNeverDivergesMuteState() {
        val bridgeMuted = AtomicBoolean(false)
        val unmuteEntered = CountDownLatch(1)
        val releaseUnmute = CountDownLatch(1)
        val pauseWhileUnmuteInFlight = AtomicBoolean(false)
        val activeMuteCalls = AtomicInteger(0)
        val overlapDetected = AtomicBoolean(false)

        val bridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long = 55L
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = count
            override fun setMuted(handle: Long, muted: Boolean) {
                if (activeMuteCalls.incrementAndGet() > 1) {
                    overlapDetected.set(true)
                }
                try {
                    if (!muted && pauseWhileUnmuteInFlight.get()) {
                        unmuteEntered.countDown()
                        releaseUnmute.await(2, TimeUnit.SECONDS)
                    }
                    bridgeMuted.set(muted)
                } finally {
                    activeMuteCalls.decrementAndGet()
                }
            }
            override fun close(handle: Long) {}
        }

        val sink = AaudioPcmSink(bridge = bridge)
        assertTrue(sink.configure(48_000, 2))

        // Deterministic preemption test:
        // 1) Mute first so ensurePlaying() must call bridge.setMuted(handle, false).
        sink.pauseAndFlush()
        assertTrue(bridgeMuted.get())

        // 2) Start ensurePlaying() on worker thread and pause it inside bridge.setMuted(false),
        //    then race pauseAndFlush() from UI thread.
        pauseWhileUnmuteInFlight.set(true)
        val workerDone = CountDownLatch(1)
        val uiDone = CountDownLatch(1)
        val worker = Thread {
            sink.ensurePlaying()
            workerDone.countDown()
        }
        worker.start()
        assertTrue(unmuteEntered.await(2, TimeUnit.SECONDS))

        val ui = Thread {
            sink.pauseAndFlush()
            uiDone.countDown()
        }
        ui.start()
        // Give UI thread time to block on nativeStateLock while worker is inside bridge.setMuted(false)
        Thread.sleep(30L)
        assertEquals("pauseAndFlush must serialize behind ensurePlaying's nativeStateLock", 1L, uiDone.count)
        releaseUnmute.countDown()

        assertTrue(workerDone.await(2, TimeUnit.SECONDS))
        assertTrue(uiDone.await(2, TimeUnit.SECONDS))
        assertFalse("bridge.setMuted calls must never overlap across threads", overlapDetected.get())
        // UI pauseAndFlush ran strictly after ensurePlaying -> bridge is muted AND nativeMuted is true!
        assertTrue(bridgeMuted.get())
        // Subsequent ensurePlaying() MUST observe nativeMuted == true and restore unmuted state on bridge!
        pauseWhileUnmuteInFlight.set(false)
        assertTrue(sink.ensurePlaying())
        assertFalse("Subsequent ensurePlaying() must unmute Rust AAudio (never permanently muted)", bridgeMuted.get())

        // 3) Stress test 300 concurrent iterations of pauseAndFlush() vs ensurePlaying()
        val stressDone = CountDownLatch(2)
        val t1 = Thread {
            repeat(300) { sink.pauseAndFlush() }
            stressDone.countDown()
        }
        val t2 = Thread {
            repeat(300) { sink.ensurePlaying() }
            stressDone.countDown()
        }
        t1.start()
        t2.start()
        assertTrue(stressDone.await(5, TimeUnit.SECONDS))
        assertFalse("Zero overlapping setMuted calls permitted under concurrency", overlapDetected.get())
        assertTrue(sink.ensurePlaying())
        assertFalse("Bridge must always be unmuted after final ensurePlaying()", bridgeMuted.get())
        sink.release()
    }

    @Test
    fun micCaptureTeardownCallsAudioRecordStopAndReleaseAtMostOnce() {
        val enteredRead = CountDownLatch(1)
        val unblockRead = CountDownLatch(1)
        val releasedLatch = CountDownLatch(1)
        val stopCalls = AtomicInteger(0)
        val releaseCalls = AtomicInteger(0)
        val stopExec = Executors.newSingleThreadExecutor()
        try {
            val backend = object : MicCaptureBackend {
                override fun createAudioInput(sampleRate: Int): MicAudioInput = object : MicAudioInput {
                    override fun startRecording() {}
                    override fun read(buffer: ByteArray, offset: Int, size: Int): Int {
                        enteredRead.countDown()
                        unblockRead.await(2, TimeUnit.SECONDS)
                        return -3
                    }
                    override fun stop() {
                        stopCalls.incrementAndGet()
                        unblockRead.countDown()
                    }
                    override fun release() {
                        releaseCalls.incrementAndGet()
                        unblockRead.countDown()
                        releasedLatch.countDown()
                    }
                }
                override fun createOpusEncoder(sampleRate: Int, channels: Int): MicOpusEncoder = object : MicOpusEncoder {
                    override fun encodeAndDrain(pcmFrame: ByteArray, ptsUs: Long, onEncoded: (Long, ByteArray) -> Unit) {}
                    override fun release() {}
                }
            }

            val mic = VelaMicCapture(
                onEncodedPacket = { _, _, _, _, _ -> true },
                backend = backend,
                stopExecutor = stopExec
            )
            assertTrue(mic.start())
            assertTrue(enteredRead.await(2, TimeUnit.SECONDS))

            // Repeated stop() calls during teardown must never produce 4x duplicate AudioRecord.stop()!
            repeat(4) { mic.stop() }
            assertTrue(releasedLatch.await(2, TimeUnit.SECONDS))
            // Drain stopExec deterministically without wall-clock sleeps.
            val drained = CountDownLatch(1)
            stopExec.execute { drained.countDown() }
            assertTrue(drained.await(2, TimeUnit.SECONDS))

            assertEquals("AudioRecord.stop() must be called at most ONCE", 1, stopCalls.get())
            assertEquals("AudioRecord.release() must be called at most ONCE", 1, releaseCalls.get())

            // Direct IdempotentMicAudioInput check: stopping before startRecording() must NOT call delegate.stop().
            val neverStartedStops = AtomicInteger(0)
            val neverStartedReleases = AtomicInteger(0)
            val wrapper = IdempotentMicAudioInput(object : MicAudioInput {
                override fun startRecording() {}
                override fun read(buffer: ByteArray, offset: Int, size: Int): Int = 0
                override fun stop() { neverStartedStops.incrementAndGet() }
                override fun release() { neverStartedReleases.incrementAndGet() }
            })
            wrapper.stop()
            wrapper.stop()
            wrapper.release()
            wrapper.release()
            assertEquals(0, neverStartedStops.get())
            assertEquals(1, neverStartedReleases.get())
        } finally {
            stopExec.shutdownNow()
        }
    }

    @Test
    fun directNativeAudioAttachDetachPropagatesMuteAndDetachesOnVariableSpeedOrRelease() {
        val attachEvents = CopyOnWriteArrayList<Pair<Long, Long>>()
        val muteEvents = CopyOnWriteArrayList<Boolean>()
        val closedHandles = CopyOnWriteArrayList<Long>()
        val bridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long = 707L
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = count
            override fun setMuted(handle: Long, muted: Boolean) {
                muteEvents += muted
            }
            override fun close(handle: Long) {
                closedHandles += handle
            }
            override fun attachDirectClient(clientHandle: Long, aaudioHandle: Long): Boolean {
                attachEvents += (clientHandle to aaudioHandle)
                return true
            }
        }
        val fakeFallback = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean = true
            override fun pauseAndFlush() {}
            override fun release() {}
        }

        val sink = AaudioPcmSink(bridge = bridge, fallbackSink = fakeFallback)
        val player = VelaAudioPlayer(initialMuted = true, pcmSink = sink)
        try {
            // Attach desktop 48kHz stereo direct Rust pipeline -> propagates initial muted=true immediately
            assertTrue(player.attachDirectNativeClient(clientHandle = 42L))
            assertTrue(player.isDirectNativeAudioActive)
            assertEquals(listOf(42L to 707L), attachEvents)
            assertEquals(listOf(true), muteEvents)

            // Unmute & mute propagate straight to native AAudio without waking Kotlin worker
            player.setMuted(false)
            player.setMuted(true)
            assertEquals(listOf(true, false, true), muteEvents)

            // Switching to variable speed (1.25x) immediately detaches direct Rust pipeline for AudioTrack
            player.setPlaybackSpeed(1.25f)
            assertFalse(player.isDirectNativeAudioActive)
            assertEquals(42L to 0L, attachEvents.last())
            assertFalse(player.attachDirectNativeClient(clientHandle = 42L))

            // Restoring 1.0x re-enables direct Rust attachment cleanly
            player.setPlaybackSpeed(1.0f)
            assertTrue(player.attachDirectNativeClient(clientHandle = 43L))
            assertTrue(player.isDirectNativeAudioActive)
            assertEquals(43L to 707L, attachEvents.last())
        } finally {
            player.release()
        }
        assertFalse(player.isDirectNativeAudioActive)
        assertEquals(43L to 0L, attachEvents.last())
        assertTrue(closedHandles.contains(707L))
    }

    @Test
    fun aaudioPcmSinkNativeOpusFastPathHandlesPacketsPlcAndFallbackCleanly() {
        val opusCalls = CopyOnWriteArrayList<ByteArray?>()
        var opusReturn = 1_920
        var openCount = 0
        val closedHandles = mutableListOf<Long>()

        val bridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long {
                openCount += 1
                return if (openCount == 1) 701L else 0L
            }

            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = count

            override fun writeOpus(handle: Long, opusBytes: ByteArray?, sampleRate: Int, channels: Int): Int {
                assertEquals(48_000, sampleRate)
                assertEquals(2, channels)
                opusCalls.add(opusBytes?.copyOf())
                return opusReturn
            }

            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun close(handle: Long) {
                closedHandles += handle
            }
        }

        val sink = AaudioPcmSink(bridge = bridge, sleepMs = {})
        assertTrue(sink.configure(48_000, 2))
        assertTrue(sink.isUsingNativeAaudio)
        assertTrue("Native AAudio at 1.0x must advertise native Opus support", sink.supportsNativeOpus())

        // 1. Normal 20ms Opus packet + null PLC call go straight through nativeAaudioWriteOpus
        val opusPayload = byteArrayOf(0x48, 0x01, 0x02, 0x03)
        assertTrue(sink.writeOpus(opusPayload))
        assertTrue(sink.writeOpus(null))
        assertEquals(2, opusCalls.size)
        assertArrayEquals(opusPayload, opusCalls[0])
        assertEquals(null, opusCalls[1])

        // 2. Return code -2 (decode/format error) disables native Opus WITHOUT closing AAudio handle!
        opusReturn = -2
        assertFalse(sink.writeOpus(opusPayload))
        assertFalse("Returning -2 must disable native Opus fast-path for MediaCodec fallback", sink.supportsNativeOpus())
        assertTrue("Returning -2 must keep AAudio handle alive for MediaCodec -> writePcm", sink.isUsingNativeAaudio)
        assertTrue(closedHandles.isEmpty())

        // 3. Release + reconfigure re-enables native Opus; return code -1 (stream disconnect) closes handle & transitions to fallback
        sink.release()
        closedHandles.clear()
        openCount = 0
        opusReturn = -1
        assertTrue(sink.configure(48_000, 2))
        assertTrue(sink.supportsNativeOpus())
        assertFalse(sink.writeOpus(opusPayload))
        assertEquals(listOf(701L), closedHandles)
        assertFalse(sink.isUsingNativeAaudio)
        assertTrue(sink.isUsingFallback)
        assertFalse(sink.supportsNativeOpus())
        sink.release()

        // 4. Regression: -1 (disconnect) -> reopen succeeds (handle 802L) -> writeOpus returns -2:
        //    must close ONLY old handle 801L, keep reopened 802L active for MediaCodec -> writePcm(),
        //    disable native Opus, and NEVER flip usingFallback=true or leak handle 802L!
        val reopenClosed = mutableListOf<Long>()
        val reopenPcmWrites = AtomicInteger(0)
        var reopenOpens = 0
        val reopenBridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long {
                reopenOpens += 1
                return if (reopenOpens == 1) 801L else 802L
            }
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int {
                assertEquals("PCM fallback must write to reopened handle 802L", 802L, handle)
                reopenPcmWrites.incrementAndGet()
                return count
            }
            override fun writeOpus(handle: Long, opusBytes: ByteArray?, sampleRate: Int, channels: Int): Int {
                return if (handle == 801L) -1 else -2
            }
            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun close(handle: Long) {
                reopenClosed += handle
            }
        }
        val reopenSink = AaudioPcmSink(bridge = reopenBridge, sleepMs = {})
        assertTrue(reopenSink.configure(48_000, 2))
        assertTrue(reopenSink.supportsNativeOpus())
        assertFalse(reopenSink.writeOpus(opusPayload))
        assertEquals("Only dead handle 801L must be closed during reopen", listOf(801L), reopenClosed)
        assertTrue("Reopened AAudio handle 802L must stay active", reopenSink.isUsingNativeAaudio)
        assertFalse("Must NOT flip to AudioTrack fallback when reopened AAudio only returned -2", reopenSink.isUsingFallback)
        assertFalse("Native Opus must be disabled after -2", reopenSink.supportsNativeOpus())
        val pcm = ByteArray(16) { 0x11 }
        assertTrue(reopenSink.writePcm(pcm, pcm.size))
        assertEquals(1, reopenPcmWrites.get())
        reopenSink.release()
        assertEquals("Release must close reopened handle 802L cleanly (zero leak)", listOf(801L, 802L), reopenClosed)
    }

    @Test
    fun audioPlayerRoutesOpusAndPlcDirectlyToNativeOpusSinkWithoutOpeningMediaCodec() {
        val receivedOpus = CopyOnWriteArrayList<ByteArray?>()
        val opusWritten = CountDownLatch(2)
        val plcWritten = CountDownLatch(1)

        val nativeOpusSink = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean = true
            override fun supportsNativeOpus(): Boolean = true
            override fun writeOpus(opusBytes: ByteArray?): Boolean {
                receivedOpus.add(opusBytes?.copyOf())
                if (opusBytes == null) {
                    plcWritten.countDown()
                } else {
                    opusWritten.countDown()
                }
                return true
            }
            override fun pauseAndFlush() {}
            override fun release() {}
        }

        val nowMs = AtomicLong(0L)
        val player = VelaAudioPlayer(initialMuted = false, pcmSink = nativeOpusSink, clockMs = { nowMs.get() })
        try {
            val pkt1 = byteArrayOf(0x11, 0x22, 0x33)
            val pkt3 = byteArrayOf(0x44, 0x55, 0x66)
            // Offer seq 1 -> plays immediately via native writeOpus (no MediaCodec created!)
            player.enqueueFrame(seq = 1, ptsUs = 20_000L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_OPUS, payload = pkt1)
            nowMs.set(25L)
            // Skip seq 2, offer seq 3 -> after gapAllowMs elapses, triggers native Opus PLC writeOpus(null) then seq 3!
            player.enqueueFrame(seq = 3, ptsUs = 60_000L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_OPUS, payload = pkt3)
            Thread.sleep(30L)
            nowMs.set(120L)

            assertTrue("Native Opus packets must play directly without MediaCodec", opusWritten.await(2, TimeUnit.SECONDS))
            assertTrue("Missing Opus sequence must invoke native Opus PLC writeOpus(null)", plcWritten.await(2, TimeUnit.SECONDS))
            assertArrayEquals(pkt1, receivedOpus[0])
            assertTrue("PLC null payload must be sent to native Opus sink", receivedOpus.any { it == null })
            assertTrue("Post-PLC Opus packet must be delivered", receivedOpus.any { it != null && it.contentEquals(pkt3) })
            assertTrue("Native Opus fast-path must run jitter buffer in 0ms pass-through mode", player.isJitterBufferPassThrough())
        } finally {
            player.release()
        }
    }

    @Test
    fun aaudioSinkPauseAndFlushCallsNativeFlushAndNotifiesDirectHandleLifecycle() {
        val flushedHandles = CopyOnWriteArrayList<Long>()
        val handleEvents = CopyOnWriteArrayList<Long>()
        val bridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long = 901L
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = count
            override fun setMuted(handle: Long, muted: Boolean) {}
            override fun flush(handle: Long) {
                flushedHandles.add(handle)
            }
            override fun getTelemetry(handle: Long): LongArray = longArrayOf(12L, 0L, 192L, 85L, 0L, 1L)
            override fun close(handle: Long) {}
        }
        val sink = AaudioPcmSink(bridge = bridge, sleepMs = {})
        sink.setNativeHandleChangedListener { h -> handleEvents.add(h) }
        assertTrue(sink.configure(48_000, 2))
        assertEquals(901L, sink.currentNativeHandle())
        assertEquals(listOf(901L), handleEvents.toList())
        assertEquals(85L, sink.getNativeTelemetry()?.get(3))

        sink.pauseAndFlush()
        assertEquals(listOf(901L), flushedHandles.toList())

        sink.release()
        assertEquals(0L, sink.currentNativeHandle())
        assertEquals(listOf(901L, 0L), handleEvents.toList())
    }

    @Test
    fun audioJitterBufferPassThroughModeDeliversZeroMsDelay() {
        val jb = AudioJitterBuffer()
        jb.setPassThroughMode(true)
        assertEquals(0, jb.targetDelayMs)
        val p1 = AudioPacket(seq = 1, ptsUs = 0L, sampleRate = 48_000, channels = 2, codec = VelaAudioPlayer.CODEC_OPUS, payload = byteArrayOf(1))
        jb.offer(p1, nowMs = 100L)
        // Immediate Play on first packet with zero priming wait
        val step = jb.pollNext(nowMs = 100L)
        assertTrue("Pass-through mode must play first packet immediately", step is AudioPlayoutStep.Play)
        assertEquals(1, (step as AudioPlayoutStep.Play).packet.seq)
    }

    @Test
    fun shouldAllowExclusiveAaudioDisablesExclusiveOnHuaweiHonorAndPreAndroid12() {
        assertFalse(shouldAllowExclusiveAaudio(manufacturer = "HUAWEI", brand = "HUAWEI", sdkInt = 31))
        assertFalse(shouldAllowExclusiveAaudio(manufacturer = "HUAWEI", brand = "HUAWEI", sdkInt = 33))
        assertFalse(shouldAllowExclusiveAaudio(manufacturer = "HONOR", brand = "HONOR", sdkInt = 34))
        assertFalse(shouldAllowExclusiveAaudio(manufacturer = "Google", brand = "google", sdkInt = 28))
        assertFalse(shouldAllowExclusiveAaudio(manufacturer = "Xiaomi", brand = "xiaomi", sdkInt = 28))
        assertFalse(shouldAllowExclusiveAaudio(manufacturer = "vivo", brand = "vivo", sdkInt = 30))
        assertTrue(shouldAllowExclusiveAaudio(manufacturer = "vivo", brand = "vivo", sdkInt = 35))
        assertTrue(shouldAllowExclusiveAaudio(manufacturer = "Google", brand = "google", sdkInt = 31))
    }

    @Test
    fun prepareDirectAaudioHandleUnmutesAfterPauseAndFlushAndForwardsAllowExclusiveFlag() {
        val openCalls = mutableListOf<Boolean>()
        val muteCalls = mutableListOf<Boolean>()
        val flushCalls = mutableListOf<Long>()
        val bridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long = 700L
            override fun open(sampleRate: Int, channels: Int, allowExclusive: Boolean): Long {
                openCalls.add(allowExclusive)
                return 701L
            }
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = count
            override fun setMuted(handle: Long, muted: Boolean) {
                muteCalls.add(muted)
            }
            override fun flush(handle: Long) {
                flushCalls.add(handle)
            }
            override fun close(handle: Long) {}
        }
        val sink = AaudioPcmSink(bridge = bridge, sleepMs = {}, allowExclusive = false)
        assertTrue(sink.configure(48_000, 2))
        assertEquals(listOf(false), openCalls)

        // Simulate disconnect/reconnect or mute/unmute lifecycle on VelaAudioPlayer:
        // pauseAndFlush() mutes Rust AAudio, then prepareDirectAaudioHandle() MUST flush any
        // pending request AND explicitly unmute (`setMuted(false)`) before direct Rust binding.
        val player = VelaAudioPlayer(pcmSink = sink, initialMuted = false)
        sink.pauseAndFlush()
        assertEquals(listOf(true), muteCalls)

        player.resetStream()
        val handle = player.prepareDirectAaudioHandle()
        assertEquals(701L, handle)
        assertEquals(
            "prepareDirectAaudioHandle must end with setMuted(false) so direct Rust audio is audible",
            false,
            muteCalls.last()
        )
        assertTrue(flushCalls.isNotEmpty())

        // Mute -> unmute toggle must also synchronously unmute native AAudio.
        muteCalls.clear()
        player.setMuted(true)
        assertEquals(0L, player.prepareDirectAaudioHandle())
        player.setMuted(false)
        assertEquals(false, muteCalls.last())
        player.release()
    }

    @Test
    fun exam_rc7_direct_aaudio_mute_reset_and_speed_switch_work_with_null_worker_and_prepareDirectAaudioHandle() {
        val muteCalls = CopyOnWriteArrayList<Boolean>()
        val flushCalls = CopyOnWriteArrayList<Long>()
        val closedHandles = CopyOnWriteArrayList<Long>()
        val handleClosedLatch = CountDownLatch(1)
        val fallbackSpeeds = CopyOnWriteArrayList<Float>()
        val bindingEvents = CopyOnWriteArrayList<Long>()
        val capturedUnblockTasks = CopyOnWriteArrayList<Runnable>()

        val bridge = object : NativeAudioBridge {
            override fun open(sampleRate: Int, channels: Int): Long = 701L
            override fun writePcm16(handle: Long, pcm: ShortArray, count: Int): Int = count
            override fun setMuted(handle: Long, muted: Boolean) {
                muteCalls.add(muted)
            }
            override fun flush(handle: Long) {
                flushCalls.add(handle)
            }
            override fun close(handle: Long) {
                closedHandles.add(handle)
                handleClosedLatch.countDown()
            }
        }
        val fakeFallback = object : AudioPcmSink {
            override fun configure(sampleRate: Int, channels: Int): Boolean = true
            override fun ensurePlaying(): Boolean = true
            override fun writePcm(pcmBytes: ByteArray, size: Int): Boolean = true
            override fun setPlaybackSpeed(rate: Float) {
                fallbackSpeeds.add(rate)
            }
            override fun pauseAndFlush() {}
            override fun release() {}
        }

        val sink = AaudioPcmSink(bridge = bridge, fallbackSink = fakeFallback, sleepMs = {})
        assertTrue(sink.configure(48_000, 2))
        assertFalse("SessionActivity binds via prepareDirectAaudioHandle, not attachDirectClient", sink.isDirectAudioAttached)

        val player = VelaAudioPlayer(
            initialMuted = false,
            pcmSink = sink,
            unblockExecutor = { task -> capturedUnblockTasks.add(task) }
        )
        player.setDirectAaudioHandleListener { handle -> bindingEvents.add(handle) }
        try {
            // Bind via prepareDirectAaudioHandle() with workerThread == null (direct Rust path).
            assertEquals(701L, player.prepareDirectAaudioHandle())

            // (1) setMuted(true) must immediately mute native AAudio AND notify direct-sink unbind (0L).
            muteCalls.clear()
            bindingEvents.clear()
            player.setMuted(true)
            assertEquals("Direct AAudio must mute immediately even when isDirectAudioAttached=false", listOf(true), muteCalls)
            assertEquals("setMuted(true) must notify direct AAudio listener with 0L to unbind Rust", listOf(0L), bindingEvents)

            // Unmuting flushes stale audio, unmutes native AAudio, and notifies direct handle ready again.
            flushCalls.clear()
            bindingEvents.clear()
            player.setMuted(false)
            assertEquals(listOf(701L), flushCalls)
            assertEquals(false, muteCalls.last())
            assertEquals(listOf(701L), bindingEvents)

            // (2) resetStream() with workerThread == null & inBlockingWrite == false must dispatch
            //     off-thread flush via unblockExecutor (never blocking caller) and leave unmuted handle ready.
            flushCalls.clear()
            muteCalls.clear()
            capturedUnblockTasks.clear()
            player.resetStream()
            assertTrue("resetStream() must stay lock-free on caller thread", flushCalls.isEmpty())
            assertEquals("resetStream() must schedule direct native flush on unblockExecutor", 1, capturedUnblockTasks.size)
            capturedUnblockTasks.first().run()
            assertEquals("Unblock task must flush native AAudio ring", listOf(701L), flushCalls)
            assertEquals("Unmuted direct AAudio must be re-enabled after resetStream flush", false, muteCalls.last())

            // (3) setPlaybackSpeed(1.25f) must immediately notify direct-sink unbind (0L) and wake
            //     the audio worker off the caller thread to close native AAudio & set fallback speed.
            bindingEvents.clear()
            player.setPlaybackSpeed(1.25f)
            assertTrue("setPlaybackSpeed(!=1.0f) must notify listener with 0L immediately", bindingEvents.firstOrNull() == 0L)
            assertTrue(
                "Audio worker must wake off caller thread and close native AAudio for variable speed",
                handleClosedLatch.await(2, TimeUnit.SECONDS)
            )
            assertTrue(closedHandles.contains(701L))
            assertTrue(fallbackSpeeds.contains(1.25f))
            assertEquals(0L, player.currentDirectAaudioHandle())
        } finally {
            player.release()
        }
    }
}
