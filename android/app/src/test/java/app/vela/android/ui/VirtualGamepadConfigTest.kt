package app.vela.android.ui

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VirtualGamepadConfigTest {

    @Test
    fun `default landscape and portrait layouts contain all controls inside safe screen bounds`() {
        val landscape = VirtualGamepadLayout.defaultLandscape()
        val portrait = VirtualGamepadLayout.defaultPortrait()

        for (layout in listOf(landscape, portrait)) {
            assertEquals(VirtualGamepadControlId.entries.size, layout.anchors.size)
            for (id in VirtualGamepadControlId.entries) {
                val anchor = layout.anchorFor(id)
                assertTrue("$id x=${anchor.x} out of bounds", anchor.x in NormalizedAnchor.MIN_X..NormalizedAnchor.MAX_X)
                assertTrue("$id y=${anchor.y} out of bounds", anchor.y in NormalizedAnchor.MIN_Y..NormalizedAnchor.MAX_Y)
            }
        }
    }

    @Test
    fun `normalized anchor clamps out of range and non-finite coordinates`() {
        assertEquals(
            NormalizedAnchor(NormalizedAnchor.MIN_X, NormalizedAnchor.MIN_Y),
            NormalizedAnchor.clamped(-0.5f, 0.0f)
        )
        assertEquals(
            NormalizedAnchor(NormalizedAnchor.MAX_X, NormalizedAnchor.MAX_Y),
            NormalizedAnchor.clamped(1.4f, 0.99f)
        )
        assertEquals(
            NormalizedAnchor(0.5f, 0.5f),
            NormalizedAnchor.clamped(Float.NaN, Float.POSITIVE_INFINITY)
        )
        assertEquals(
            NormalizedAnchor(0.5f, 0.5f),
            NormalizedAnchor(Float.NEGATIVE_INFINITY, Float.NaN).clamped()
        )
    }

    @Test
    fun `glyph style labels match Xbox and PlayStation conventions`() {
        val xbox = VirtualGamepadGlyphStyle.XBOX
        assertEquals("A", xbox.southLabel)
        assertEquals("B", xbox.eastLabel)
        assertEquals("X", xbox.westLabel)
        assertEquals("Y", xbox.northLabel)
        assertEquals("LB", xbox.leftBumperLabel)
        assertEquals("RB", xbox.rightBumperLabel)
        assertEquals("LT", xbox.leftTriggerLabel)
        assertEquals("RT", xbox.rightTriggerLabel)
        assertEquals("View", xbox.backLabel)
        assertEquals("Menu", xbox.startLabel)
        assertNull(xbox.touchpadLabel)

        val ps = VirtualGamepadGlyphStyle.PLAYSTATION
        assertEquals("×", ps.southLabel)
        assertEquals("○", ps.eastLabel)
        assertEquals("□", ps.westLabel)
        assertEquals("△", ps.northLabel)
        assertEquals("L1", ps.leftBumperLabel)
        assertEquals("R1", ps.rightBumperLabel)
        assertEquals("L2", ps.leftTriggerLabel)
        assertEquals("R2", ps.rightTriggerLabel)
        assertEquals("Create", ps.backLabel)
        assertEquals("Options", ps.startLabel)
        assertEquals("Touchpad", ps.touchpadLabel)
    }

    @Test
    fun `config sanitized clamps opacity scale and look sensitivity`() {
        val extremeLow = VirtualGamepadConfig(
            opacity = 0.01f,
            scale = 0.2f,
            lookSensitivity = -2f
        ).sanitized()
        assertEquals(VirtualGamepadConfig.MIN_OPACITY, extremeLow.opacity, 0.0001f)
        assertEquals(VirtualGamepadConfig.MIN_SCALE, extremeLow.scale, 0.0001f)
        assertEquals(VirtualGamepadConfig.MIN_LOOK_SENSITIVITY, extremeLow.lookSensitivity, 0.0001f)

        val extremeHigh = VirtualGamepadConfig(
            opacity = 2.0f,
            scale = 3.0f,
            lookSensitivity = 9.0f
        ).sanitized()
        assertEquals(VirtualGamepadConfig.MAX_OPACITY, extremeHigh.opacity, 0.0001f)
        assertEquals(VirtualGamepadConfig.MAX_SCALE, extremeHigh.scale, 0.0001f)
        assertEquals(VirtualGamepadConfig.MAX_LOOK_SENSITIVITY, extremeHigh.lookSensitivity, 0.0001f)

        val nonFinite = VirtualGamepadConfig(
            opacity = Float.NaN,
            scale = Float.POSITIVE_INFINITY,
            lookSensitivity = Float.NEGATIVE_INFINITY
        ).sanitized()
        assertEquals(VirtualGamepadConfig.DEFAULT_OPACITY, nonFinite.opacity, 0.0001f)
        assertEquals(VirtualGamepadConfig.DEFAULT_SCALE, nonFinite.scale, 0.0001f)
        assertEquals(VirtualGamepadConfig.DEFAULT_LOOK_SENSITIVITY, nonFinite.lookSensitivity, 0.0001f)
    }

    @Test
    fun `full config JSON roundtrip preserves settings and custom anchors`() {
        val custom = VirtualGamepadConfig(
            glyphStyle = VirtualGamepadGlyphStyle.PLAYSTATION,
            rightZoneMode = VirtualRightZoneMode.TWIN_STICK,
            opacity = 0.81f,
            scale = 1.2f,
            lookSensitivity = 1.65f,
            showDpad = false,
            hapticOnPress = false,
            enableThrottleLockToggle = false,
            landscapeLayout = VirtualGamepadLayout.defaultLandscape()
                .withAnchor(VirtualGamepadControlId.LEFT_STICK, NormalizedAnchor(0.20f, 0.62f))
                .withAnchor(VirtualGamepadControlId.FACE_CLUSTER, NormalizedAnchor(0.81f, 0.58f)),
            portraitLayout = VirtualGamepadLayout.defaultPortrait()
                .withAnchor(VirtualGamepadControlId.CENTER_BAR, NormalizedAnchor(0.50f, 0.45f))
        )

        val rawJson = custom.toJsonString()
        val parsed = VirtualGamepadConfig.fromJson(rawJson)

        assertEquals(VirtualGamepadGlyphStyle.PLAYSTATION, parsed.glyphStyle)
        assertEquals(VirtualRightZoneMode.TWIN_STICK, parsed.rightZoneMode)
        assertEquals(0.81f, parsed.opacity, 0.0001f)
        assertEquals(1.2f, parsed.scale, 0.0001f)
        assertEquals(1.65f, parsed.lookSensitivity, 0.0001f)
        assertFalse(parsed.showDpad)
        assertFalse(parsed.hapticOnPress)
        assertFalse(parsed.enableThrottleLockToggle)
        assertEquals(0.20f, parsed.landscapeLayout.anchorFor(VirtualGamepadControlId.LEFT_STICK).x, 0.0001f)
        assertEquals(0.62f, parsed.landscapeLayout.anchorFor(VirtualGamepadControlId.LEFT_STICK).y, 0.0001f)
        assertEquals(0.81f, parsed.landscapeLayout.anchorFor(VirtualGamepadControlId.FACE_CLUSTER).x, 0.0001f)
        assertEquals(0.58f, parsed.landscapeLayout.anchorFor(VirtualGamepadControlId.FACE_CLUSTER).y, 0.0001f)
        assertEquals(0.45f, parsed.portraitLayout.anchorFor(VirtualGamepadControlId.CENTER_BAR).y, 0.0001f)
    }

    @Test
    fun `malformed partial and corrupt JSON gracefully falls back to safe defaults`() {
        assertEquals(VirtualGamepadConfig.DEFAULT, VirtualGamepadConfig.fromJson(null as String?))
        assertEquals(VirtualGamepadConfig.DEFAULT, VirtualGamepadConfig.fromJson(""))
        assertEquals(VirtualGamepadConfig.DEFAULT, VirtualGamepadConfig.fromJson("{corrupt json"))
        assertEquals(VirtualGamepadConfig.DEFAULT, VirtualGamepadConfig.fromJson("[]"))

        val partialAndBad = """
            {
              "glyphStyle": "SEGA_DREAMCAST",
              "rightZoneMode": 42,
              "opacity": 99.0,
              "scale": "not_a_number",
              "lookSensitivity": -4.5,
              "showDpad": "invalid_bool",
              "landscapeLayout": {
                "LEFT_STICK": {"x": -1.0, "y": 5.0},
                "DPAD": {"x": "oops"}
              }
            }
        """.trimIndent()

        val parsed = VirtualGamepadConfig.fromJson(partialAndBad)
        assertEquals(VirtualGamepadGlyphStyle.XBOX, parsed.glyphStyle)
        assertEquals(VirtualRightZoneMode.TWIN_STICK, parsed.rightZoneMode)
        assertEquals(VirtualGamepadConfig.MAX_OPACITY, parsed.opacity, 0.0001f)
        assertEquals(VirtualGamepadConfig.DEFAULT_SCALE, parsed.scale, 0.0001f)
        assertEquals(VirtualGamepadConfig.MIN_LOOK_SENSITIVITY, parsed.lookSensitivity, 0.0001f)
        assertTrue(parsed.showDpad)

        val clampedStick = parsed.landscapeLayout.anchorFor(VirtualGamepadControlId.LEFT_STICK)
        assertEquals(NormalizedAnchor.MIN_X, clampedStick.x, 0.0001f)
        assertEquals(NormalizedAnchor.MAX_Y, clampedStick.y, 0.0001f)

        val fallbackDpad = parsed.landscapeLayout.anchorFor(VirtualGamepadControlId.DPAD)
        val defaultDpad = VirtualGamepadLayout.defaultLandscape().anchorFor(VirtualGamepadControlId.DPAD)
        assertEquals(defaultDpad, fallbackDpad)
    }

    @Test
    fun `layout JSON roundtrip and orientation reset isolate landscape and portrait`() {
        val original = VirtualGamepadConfig.DEFAULT
            .withUpdatedAnchor(true, VirtualGamepadControlId.LEFT_STICK, NormalizedAnchor(0.25f, 0.55f))
            .withUpdatedAnchor(false, VirtualGamepadControlId.LEFT_STICK, NormalizedAnchor(0.30f, 0.65f))

        val resetLandscapeOnly = original.withResetLayout(isLandscape = true)
        assertEquals(
            VirtualGamepadLayout.defaultLandscape().anchorFor(VirtualGamepadControlId.LEFT_STICK),
            resetLandscapeOnly.landscapeLayout.anchorFor(VirtualGamepadControlId.LEFT_STICK)
        )
        assertEquals(
            NormalizedAnchor(0.30f, 0.65f),
            resetLandscapeOnly.portraitLayout.anchorFor(VirtualGamepadControlId.LEFT_STICK)
        )

        val layoutRaw = original.landscapeLayout.toJsonString()
        val layoutParsed = VirtualGamepadLayout.fromJson(layoutRaw, VirtualGamepadLayout.defaultLandscape())
        assertEquals(original.landscapeLayout, layoutParsed)
        assertEquals(
            VirtualGamepadLayout.defaultPortrait(),
            VirtualGamepadLayout.fromJson(null as JSONObject?, VirtualGamepadLayout.defaultPortrait())
        )
    }

    @Test
    fun `defaults use TWIN_STICK mode and 10 to 100 percent opacity range`() {
        assertEquals(VirtualRightZoneMode.TWIN_STICK, VirtualGamepadConfig.DEFAULT.rightZoneMode)
        assertEquals(VirtualRightZoneMode.TWIN_STICK, VirtualRightZoneMode.fromNameOrDefault(null))
        assertEquals(VirtualRightZoneMode.TWIN_STICK, VirtualRightZoneMode.fromNameOrDefault("UNKNOWN"))
        assertEquals(VirtualRightZoneMode.SWIPE_LOOK, VirtualRightZoneMode.fromNameOrDefault("SWIPE_LOOK"))

        assertEquals(0.10f, VirtualGamepadConfig.MIN_OPACITY, 0.0001f)
        assertEquals(1.00f, VirtualGamepadConfig.MAX_OPACITY, 0.0001f)
        assertEquals(0.50f, VirtualGamepadConfig.DEFAULT_OPACITY, 0.0001f)

        assertEquals(0.10f, VirtualGamepadConfig.sanitizeOpacity(0.10f), 0.0001f)
        assertEquals(1.00f, VirtualGamepadConfig.sanitizeOpacity(1.00f), 0.0001f)
        assertEquals(0.10f, VirtualGamepadConfig.sanitizeOpacity(0.02f), 0.0001f)
        assertEquals(1.00f, VirtualGamepadConfig.sanitizeOpacity(1.25f), 0.0001f)
    }

    @Test
    fun `default landscape right stick and ABXY cluster have non overlapping ergonomic separation`() {
        val landscape = VirtualGamepadLayout.defaultLandscape()
        val rStick = landscape.anchorFor(VirtualGamepadControlId.RIGHT_STICK)
        val face = landscape.anchorFor(VirtualGamepadControlId.FACE_CLUSTER)
        val leftShoulders = landscape.anchorFor(VirtualGamepadControlId.LEFT_SHOULDERS)
        val rightShoulders = landscape.anchorFor(VirtualGamepadControlId.RIGHT_SHOULDERS)

        assertEquals(0.74f, rStick.x, 0.0001f)
        assertEquals(0.72f, rStick.y, 0.0001f)
        assertEquals(0.15f, leftShoulders.y, 0.0001f)
        assertEquals(0.15f, rightShoulders.y, 0.0001f)

        // Check rendered circle separation on standard 850x390 and 915x412 landscape phones
        // Right stick outer circle radius = 132 * 0.44 = 58.08dp
        // Face cluster outer button radius = 138 * (0.31 + 0.17) = 66.24dp
        val minCenterDist = 132f * 0.44f + 138f * (0.31f + 0.17f)
        for ((w, h) in listOf(850f to 390f, 915f to 412f)) {
            val dist = kotlin.math.hypot((face.x - rStick.x) * w, (face.y - rStick.y) * h)
            assertTrue("Expected separation >= $minCenterDist on ${w}x$h, got $dist", dist >= minCenterDist)
        }
    }
}
