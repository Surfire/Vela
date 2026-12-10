package app.vela.android.audio

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder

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
    fun jitterBufferReordersOutOfOrderPacketsDropsDuplicatesAndClampsDelayTo40To80Ms() {
        val jb = AudioJitterBuffer()
        assertTrue(jb.targetDelayMs in 40..80)

        fun pkt(seq: Int, ptsMs: Long): AudioPacket = AudioPacket(
            seq = seq,
            ptsUs = ptsMs * 1_000L,
            sampleRate = 48_000,
            channels = 2,
            codec = VelaAudioPlayer.CODEC_OPUS,
            payload = byteArrayOf(seq.toByte()),
            durationMs = 20
        )

        // Arrival order: 2, 1, 3 (each 20ms) -> should prime once 40ms buffered and emit 1, 2, 3!
        jb.offer(pkt(2, 40L), nowMs = 100L)
        assertTrue(jb.pollNext(nowMs = 105L) is AudioPlayoutStep.Wait)

        jb.offer(pkt(1, 20L), nowMs = 110L)
        jb.offer(pkt(3, 60L), nowMs = 120L)

        val step1 = jb.pollNext(nowMs = 140L)
        assertTrue(step1 is AudioPlayoutStep.Play)
        assertEquals(1, (step1 as AudioPlayoutStep.Play).packet.seq)

        // Late duplicate of seq=1 must be dropped silently
        jb.offer(pkt(1, 20L), nowMs = 142L)

        val step2 = jb.pollNext(nowMs = 141L)
        assertTrue(step2 is AudioPlayoutStep.Play)
        assertEquals(2, (step2 as AudioPlayoutStep.Play).packet.seq)

        val step3 = jb.pollNext(nowMs = 142L)
        assertTrue(step3 is AudioPlayoutStep.Play)
        assertEquals(3, (step3 as AudioPlayoutStep.Play).packet.seq)

        // Heavy network jitter must adapt targetDelayMs upward but stay strictly clamped to [40, 80]ms
        var t = 200L
        for (s in 4..40) {
            t += if (s % 2 == 0) 2L else 55L
            jb.offer(pkt(s, s * 20L), nowMs = t)
            assertTrue("Target delay must remain within 40..80ms, got ${jb.targetDelayMs}", jb.targetDelayMs in 40..80)
        }
        assertEquals(80, jb.targetDelayMs)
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

        // Prime with seq 10, 11, then skip 12 and deliver 13, 14
        jb.offer(pkt(10), nowMs = 0L)
        jb.offer(pkt(11), nowMs = 20L)
        jb.offer(pkt(13), nowMs = 60L)
        jb.offer(pkt(14), nowMs = 80L)

        assertEquals(10, (jb.pollNext(80L) as AudioPlayoutStep.Play).packet.seq)
        assertEquals(11, (jb.pollNext(80L) as AudioPlayoutStep.Play).packet.seq)

        // seq 12 is missing while 13, 14 are buffered -> wait briefly for out-of-order arrival,
        // then conceal seq 12 once gapAllowMs elapses and continue with 13, 14!
        assertTrue(jb.pollNext(80L) is AudioPlayoutStep.Wait)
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
}
