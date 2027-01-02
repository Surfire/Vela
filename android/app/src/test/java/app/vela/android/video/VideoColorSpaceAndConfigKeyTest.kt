package app.vela.android.video

import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VideoColorSpaceAndConfigKeyTest {

    @Test
    fun resolveDesiredWindowColorModeUsesDefaultForSdrBt709EvenOnWideGamutHdrPanels() {
        val sdrDefault = VideoColorSpaceSpec.fromProtocol(colorPrimaries = null, colorTransfer = null)
        val sdrBt709 = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "bt709", colorTransfer = "bt709")
        val sdrSrgb = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "srgb", colorTransfer = "srgb")

        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_DEFAULT,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = sdrDefault,
                colorPrimaries = null,
                supportsWideColorGamut = true,
                supportsHdr = true
            )
        )
        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_DEFAULT,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = sdrBt709,
                colorPrimaries = "bt709",
                supportsWideColorGamut = true,
                supportsHdr = true
            )
        )
        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_DEFAULT,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = sdrSrgb,
                colorPrimaries = "srgb",
                supportsWideColorGamut = true,
                supportsHdr = true
            )
        )
    }

    @Test
    fun resolveDesiredWindowColorModeSelectsWideColorGamutOnlyForDisplayP3WhenSupported() {
        val p3Spec = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "display_p3", colorTransfer = "srgb")
        assertFalse(p3Spec.isHdr)

        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_WIDE_COLOR_GAMUT,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = p3Spec,
                colorPrimaries = "display_p3",
                supportsWideColorGamut = true,
                supportsHdr = true
            )
        )
        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_WIDE_COLOR_GAMUT,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = p3Spec,
                colorPrimaries = "  Display_P3 ",
                supportsWideColorGamut = true,
                supportsHdr = false
            )
        )
        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_DEFAULT,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = p3Spec,
                colorPrimaries = "display_p3",
                supportsWideColorGamut = false,
                supportsHdr = true
            )
        )
    }

    @Test
    fun resolveDesiredWindowColorModeSelectsHdrForPqAndHlgAndFallsBackWhenUnsupported() {
        val pqSpec = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "bt2020", colorTransfer = "pq")
        val hlgSpec = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "bt2020", colorTransfer = "hlg")
        assertTrue(pqSpec.isHdr)
        assertTrue(hlgSpec.isHdr)

        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_HDR,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = pqSpec,
                colorPrimaries = "bt2020",
                supportsWideColorGamut = true,
                supportsHdr = true
            )
        )
        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_HDR,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = hlgSpec,
                colorPrimaries = "bt2020",
                supportsWideColorGamut = false,
                supportsHdr = true
            )
        )
        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_DEFAULT,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = pqSpec,
                colorPrimaries = "bt2020",
                supportsWideColorGamut = true,
                supportsHdr = false
            )
        )
        assertEquals(
            VideoColorSpaceSpec.WINDOW_COLOR_MODE_DEFAULT,
            VideoColorSpaceSpec.resolveDesiredWindowColorMode(
                colorSpec = hlgSpec,
                colorPrimaries = "bt2020",
                supportsWideColorGamut = true,
                supportsHdr = false
            )
        )
    }

    @Test
    fun videoCodecConfigKeyDetectsColorRangeChangesForMediaCodecReconfigure() {
        val autoSpec = VideoColorSpaceSpec(
            colorRange = VideoColorSpaceSpec.COLOR_RANGE_AUTO,
            colorStandard = VideoColorSpaceSpec.COLOR_STANDARD_BT709,
            colorTransfer = VideoColorSpaceSpec.COLOR_TRANSFER_SDR_VIDEO
        )
        val limitedSpec = autoSpec.copy(colorRange = VideoColorSpaceSpec.COLOR_RANGE_LIMITED)
        val fullSpec = autoSpec.copy(colorRange = VideoColorSpaceSpec.COLOR_RANGE_FULL)

        val autoKey = VideoCodecConfigKey.fromFrame(1920, 1080, codecId = 2, flags = 0, colorSpace = autoSpec)
        val limitedKey = VideoCodecConfigKey.fromFrame(1920, 1080, codecId = 2, flags = 0, colorSpace = limitedSpec)
        val fullKey = VideoCodecConfigKey.fromFrame(1920, 1080, codecId = 2, flags = 0, colorSpace = fullSpec)

        assertEquals(VideoColorSpaceSpec.COLOR_RANGE_AUTO, autoKey.colorRange)
        assertEquals(VideoColorSpaceSpec.COLOR_RANGE_LIMITED, limitedKey.colorRange)
        assertEquals(VideoColorSpaceSpec.COLOR_RANGE_FULL, fullKey.colorRange)

        assertFalse("AUTO -> LIMITED must trigger codec reconfigure", autoKey.matchesActiveCodec(limitedKey))
        assertFalse("LIMITED -> FULL must trigger codec reconfigure", limitedKey.matchesActiveCodec(fullKey))
        assertFalse("AUTO -> FULL must trigger codec reconfigure", autoKey.matchesActiveCodec(fullKey))
        assertFalse(
            "Adaptive playback bounds must NOT bypass colorRange mismatch",
            autoKey.matchesActiveCodec(limitedKey, adaptiveMaxWidth = 3840, adaptiveMaxHeight = 2160)
        )
        assertTrue(
            "Identical colorRange remains compatible across adaptive DRS",
            limitedKey.matchesActiveCodec(
                limitedKey.copy(width = 1280, height = 720),
                adaptiveMaxWidth = 3840,
                adaptiveMaxHeight = 2160
            )
        )
    }

    @Test
    fun hdr10Cta861StaticMetadataEncodesSt2086GbrToRgbLittleEndianAndLuminanceUnits() {
        val actual = Hdr10Cta861StaticMetadata.DEFAULT_DISPLAY_P3_1000.encodeCta861Type1()
        val expected = byteArrayOf(
            0x00, // Static Metadata Descriptor Type 1
            0xD0.toByte(), 0x84.toByte(), // rx = 34000 (0.680)
            0x80.toByte(), 0x3E.toByte(), // ry = 16000 (0.320)
            0xC2.toByte(), 0x33.toByte(), // gx = 13250 (0.265)
            0xC4.toByte(), 0x86.toByte(), // gy = 34500 (0.690)
            0x4C.toByte(), 0x1D.toByte(), // bx = 7500  (0.150)
            0xB8.toByte(), 0x0B.toByte(), // by = 3000  (0.060)
            0x13.toByte(), 0x3D.toByte(), // wx = 15635 (0.3127)
            0x42.toByte(), 0x40.toByte(), // wy = 16450 (0.3290)
            0xE8.toByte(), 0x03.toByte(), // max_lum = 1000 cd/m^2 (scaled from 10_000_000 * 0.0001)
            0x32.toByte(), 0x00.toByte(), // min_lum = 50 (0.0050 cd/m^2 in 0.0001 units)
            0xE8.toByte(), 0x03.toByte(), // max_cll = 1000 cd/m^2
            0x90.toByte(), 0x01.toByte()  // max_fall = 400 cd/m^2
        )
        assertEquals(Hdr10Cta861StaticMetadata.CTA861_HDR_STATIC_INFO_LEN, actual.size)
        assertArrayEquals(expected, actual)

        val custom = Hdr10Cta861StaticMetadata(
            mastering = St2086MasteringDisplay(
                redX = 35_400,
                redY = 14_600,
                greenX = 8_500,
                greenY = 39_850,
                blueX = 6_550,
                blueY = 2_300,
                whitePointX = 15_635,
                whitePointY = 16_450,
                maxLuminance00001Nits = 40_000_000L, // 4000 nits
                minLuminance00001Nits = 10L          // 0.001 nits
            ),
            cll = ContentLightLevelInfo(maxCllNits = 2_500, maxFallNits = 600)
        ).encodeCta861Type1()
        val le = ByteBuffer.wrap(custom).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(0, le.get().toInt() and 0xFF)
        assertEquals(35_400, le.short.toInt() and 0xFFFF)
        assertEquals(14_600, le.short.toInt() and 0xFFFF)
        assertEquals(8_500, le.short.toInt() and 0xFFFF)
        assertEquals(39_850, le.short.toInt() and 0xFFFF)
        assertEquals(6_550, le.short.toInt() and 0xFFFF)
        assertEquals(2_300, le.short.toInt() and 0xFFFF)
        assertEquals(15_635, le.short.toInt() and 0xFFFF)
        assertEquals(16_450, le.short.toInt() and 0xFFFF)
        assertEquals(4_000, le.short.toInt() and 0xFFFF)
        assertEquals(10, le.short.toInt() and 0xFFFF)
        assertEquals(2_500, le.short.toInt() and 0xFFFF)
        assertEquals(600, le.short.toInt() and 0xFFFF)
    }

    @Test
    fun hdr10PrefixSeiParserUnescapesRbspAndExtracts137And144() {
        fun escapeRbsp(rbsp: ByteArray): ByteArray {
            val out = ArrayList<Byte>(rbsp.size + 8)
            var zeros = 0
            for (raw in rbsp) {
                val b = raw.toInt() and 0xFF
                if (zeros == 2 && b <= 0x03) {
                    out.add(0x03.toByte())
                    zeros = 0
                }
                out.add(raw)
                zeros = if (b == 0x00) zeros + 1 else 0
            }
            return out.toByteArray()
        }

        val rbspBuf = java.io.ByteArrayOutputStream()
        // 1) Multi-byte size user_data_unregistered SEI (type 5, size 260 = 0xFF + 5)
        rbspBuf.write(5)
        rbspBuf.write(0xFF)
        rbspBuf.write(5)
        repeat(260) { rbspBuf.write(0xAB) }
        // 2) SEI 137 (24 bytes BE in ST 2086 G, B, R order) with 0x00 0x00 0x03 triggers
        rbspBuf.write(137)
        rbspBuf.write(24)
        val md137 = ByteBuffer.allocate(24).order(ByteOrder.BIG_ENDIAN).apply {
            putShort(13_250.toShort()) // Gx
            putShort(34_500.toShort()) // Gy
            putShort(0x1D00.toShort()) // Bx (ends in 0x00)
            putShort(0x0001.toShort()) // By (00 01 -> forces 00 00 03 01 escape!)
            putShort(34_000.toShort()) // Rx
            putShort(16_000.toShort()) // Ry
            putShort(15_635.toShort()) // Wx
            putShort(16_450.toShort()) // Wy
            putInt(15_000_000)         // 1500 nits
            putInt(50)                 // 0.005 nits (00 00 00 32 -> forces 00 00 03 00 32 escape!)
        }.array()
        rbspBuf.write(md137)
        // 3) SEI 144 (4 bytes BE: MaxCLL = 1400, MaxFALL = 350)
        rbspBuf.write(144)
        rbspBuf.write(4)
        val cll144 = ByteBuffer.allocate(4).order(ByteOrder.BIG_ENDIAN).apply {
            putShort(1_400.toShort())
            putShort(350.toShort())
        }.array()
        rbspBuf.write(cll144)
        rbspBuf.write(0x80)

        val rawRbsp = rbspBuf.toByteArray()
        val escaped = escapeRbsp(rawRbsp)
        assertTrue("Expected emulation prevention 0x03 bytes", escaped.size > rawRbsp.size)
        assertArrayEquals(rawRbsp, Hdr10Cta861StaticMetadata.unescapeHevcRbsp(escaped))

        val annexB = java.io.ByteArrayOutputStream().apply {
            write(byteArrayOf(0x00, 0x00, 0x00, 0x01, (32 shl 1).toByte(), 0x01, 0x11))
            write(byteArrayOf(0x00, 0x00, 0x01, (33 shl 1).toByte(), 0x01, 0x22))
            write(byteArrayOf(0x00, 0x00, 0x00, 0x01, 0x4E, 0x01)) // PREFIX_SEI_NUT (39)
            write(escaped)
            write(byteArrayOf(0x00, 0x00, 0x00, 0x01, (19 shl 1).toByte(), 0x01, 0x33)) // IDR_W_RADL
        }.toByteArray()

        val parsed = Hdr10Cta861StaticMetadata.parseHevcPrefixSei(annexB)
        val md = parsed.masteringDisplay
        assertNotNull(md)
        assertEquals(34_000, md!!.redX)
        assertEquals(16_000, md.redY)
        assertEquals(13_250, md.greenX)
        assertEquals(34_500, md.greenY)
        assertEquals(0x1D00, md.blueX)
        assertEquals(0x0001, md.blueY)
        assertEquals(15_000_000L, md.maxLuminance00001Nits)
        assertEquals(50L, md.minLuminance00001Nits)

        val cll = parsed.contentLightLevel
        assertNotNull(cll)
        assertEquals(1_400, cll!!.maxCllNits)
        assertEquals(350, cll.maxFallNits)
    }

    @Test
    fun hdrStaticInfoByteBufferAttachedStrictlyForSt2084AndOmittedForSdrAndHlg() {
        val pqSpec = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "bt2020", colorTransfer = "pq")
        val sdrSpec = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "bt709", colorTransfer = "bt709")
        val p3SdrSpec = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "display_p3", colorTransfer = "srgb")
        val hlgSpec = VideoColorSpaceSpec.fromProtocol(colorPrimaries = "bt2020", colorTransfer = "hlg")

        val pqKey = VideoCodecConfigKey.fromFrame(
            width = 2560,
            height = 1440,
            codecId = 2,
            flags = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME or VideoCodecConfigKey.VIDEO_FLAG_TEN_BIT,
            colorSpace = pqSpec
        )
        val pqResolved = Hdr10Cta861StaticMetadata.resolveForConfigKey(pqKey, ByteArray(0))
        assertNotNull(pqResolved)
        assertEquals(25, pqResolved!!.size)

        var attachedKey: String? = null
        var attachedBuf: ByteBuffer? = null
        val didAttachPq = Hdr10Cta861StaticMetadata.applyToFormatIfPq(
            colorTransfer = pqKey.colorTransfer,
            hdrStaticInfo = pqResolved
        ) { k, buf ->
            attachedKey = k
            attachedBuf = buf
        }
        assertTrue(didAttachPq)
        assertEquals("hdr-static-info", attachedKey)
        assertNotNull(attachedBuf)
        assertEquals(0, attachedBuf!!.position())
        assertEquals(25, attachedBuf!!.remaining())

        // CRITICAL RED LINE: SDR 8-bit, SDR 10-bit, Display P3 sRGB, Linear, and HLG MUST NEVER attach hdr-static-info!
        for (nonPqSpec in listOf(
            sdrSpec,
            p3SdrSpec,
            hlgSpec,
            VideoColorSpaceSpec(colorTransfer = VideoColorSpaceSpec.COLOR_TRANSFER_LINEAR)
        )) {
            val key = VideoCodecConfigKey.fromFrame(
                width = 2560,
                height = 1440,
                codecId = 2,
                flags = VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME or VideoCodecConfigKey.VIDEO_FLAG_TEN_BIT,
                colorSpace = nonPqSpec
            )
            assertNull(Hdr10Cta861StaticMetadata.resolveForConfigKey(key, pqResolved))
            var unexpectedlyCalled = false
            val attached = Hdr10Cta861StaticMetadata.applyToFormatIfPq(
                colorTransfer = key.colorTransfer,
                hdrStaticInfo = pqResolved
            ) { _, _ ->
                unexpectedlyCalled = true
            }
            assertFalse(attached)
            assertFalse(unexpectedlyCalled)
        }
    }
}
