package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
}
