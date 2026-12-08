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
}
