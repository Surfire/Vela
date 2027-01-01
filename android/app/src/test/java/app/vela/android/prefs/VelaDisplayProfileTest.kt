package app.vela.android.prefs

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs

class VelaDisplayProfileTest {

    private fun assertSpecInvariants(
        containerW: Int,
        containerH: Int,
        spec: TargetDisplaySpec,
        maxAspectError: Double = 0.03,
        alignmentPx: Int = 16
    ) {
        assertEquals("scale must always be @2x HiDPI", 2, spec.scale)
        assertEquals("width must be ${alignmentPx}px aligned", 0, spec.pixelWidth % alignmentPx)
        assertEquals("height must be ${alignmentPx}px aligned", 0, spec.pixelHeight % alignmentPx)
        assertEquals(containerH >= containerW, spec.isPortrait)

        val shortPx = minOf(spec.pixelWidth, spec.pixelHeight)
        val longPx = maxOf(spec.pixelWidth, spec.pixelHeight)
        assertTrue("short edge $shortPx >= 720", shortPx >= VelaDisplayProfile.MIN_SHORT_PX)
        assertTrue("long edge $longPx >= 1280", longPx >= VelaDisplayProfile.MIN_LONG_PX)
        assertTrue("short edge $shortPx <= 2400", shortPx <= VelaDisplayProfile.MAX_SHORT_PX)
        assertTrue("long edge $longPx <= 3840", longPx <= VelaDisplayProfile.MAX_LONG_PX)

        val containerAspect = maxOf(containerW, containerH).toDouble() / minOf(containerW, containerH).toDouble()
        val targetAspect = longPx.toDouble() / shortPx.toDouble()
        val relError = abs(targetAspect - containerAspect) / containerAspect
        assertTrue(
            "aspect ratio mismatch: container=$containerAspect target=$targetAspect relError=$relError",
            relError <= maxAspectError
        )
    }

    @Test
    fun classifiesPhoneFoldableAndTabletFormFactors() {
        // Flagship phone: 1260x2800 @ 3.0x -> 420dp short edge
        assertEquals(DeviceFormFactor.PHONE, VelaDisplayProfile.classifyFormFactor(1260, 2800, 3.0f))
        // Foldable cover screen: 1080x2520 @ 3.0x -> 360dp short edge
        assertEquals(DeviceFormFactor.PHONE, VelaDisplayProfile.classifyFormFactor(1080, 2520, 3.0f))
        // Unfolded foldable (square-ish): 2156x1916 @ 2.75x -> 696dp short edge, aspect 1.125
        assertEquals(DeviceFormFactor.FOLDABLE, VelaDisplayProfile.classifyFormFactor(2156, 1916, 2.75f))
        // Exact boundary: 600dp short edge, aspect 1.35 -> FOLDABLE
        assertEquals(DeviceFormFactor.FOLDABLE, VelaDisplayProfile.classifyFormFactor(1200, 1620, 2.0f))
        // Just over 1.35 aspect at >= 600dp -> TABLET
        assertEquals(DeviceFormFactor.TABLET, VelaDisplayProfile.classifyFormFactor(1200, 1632, 2.0f))
        // 11" Tablet: 2560x1600 @ 2.0x -> 800dp short edge, aspect 1.60
        assertEquals(DeviceFormFactor.TABLET, VelaDisplayProfile.classifyFormFactor(2560, 1600, 2.0f))
        // 13" Tablet: 2960x1848 @ 2.0x -> 924dp short edge, aspect 1.60
        assertEquals(DeviceFormFactor.TABLET, VelaDisplayProfile.classifyFormFactor(2960, 1848, 2.0f))
    }

    @Test
    fun phonePortraitAllPresets() {
        val w = 1260
        val h = 2800
        val density = 3.0f

        val comfort = VelaDisplayProfile.computeTargetVirtualDisplay(w, h, density, DisplayZoomPreset.COMFORT)
        val standard = VelaDisplayProfile.computeTargetVirtualDisplay(w, h, density, DisplayZoomPreset.STANDARD)
        val compact = VelaDisplayProfile.computeTargetVirtualDisplay(w, h, density, DisplayZoomPreset.COMPACT)

        listOf(comfort, standard, compact).forEach {
            assertEquals(DeviceFormFactor.PHONE, it.formFactor)
            assertTrue(it.isPortrait)
            assertSpecInvariants(w, h, it)
        }

        // Exact short edges: 448*2=896, 528*2=1056, 624*2=1248
        assertEquals(896, comfort.pixelWidth)
        assertEquals(1056, standard.pixelWidth)
        assertEquals(1248, compact.pixelWidth)
        assertTrue(comfort.pixelHeight < standard.pixelHeight && standard.pixelHeight < compact.pixelHeight)
    }

    @Test
    fun phoneLandscapeAllPresets() {
        val w = 2800
        val h = 1260
        val density = 3.0f

        for (preset in DisplayZoomPreset.entries) {
            val portrait = VelaDisplayProfile.computeTargetVirtualDisplay(h, w, density, preset)
            val landscape = VelaDisplayProfile.computeTargetVirtualDisplay(w, h, density, preset)
            val align = if (preset == DisplayZoomPreset.NATIVE) 2 else 16
            assertEquals(DeviceFormFactor.PHONE, landscape.formFactor)
            assertFalse(landscape.isPortrait)
            assertSpecInvariants(w, h, landscape, alignmentPx = align)
            // Landscape is exact transpose of Portrait for same container dimensions
            assertEquals(portrait.pixelHeight, landscape.pixelWidth)
            assertEquals(portrait.pixelWidth, landscape.pixelHeight)
        }
    }

    @Test
    fun foldableFoldedVsUnfoldedSquareAspect() {
        // Folded cover screen (tall phone)
        val folded = VelaDisplayProfile.computeTargetVirtualDisplay(1080, 2520, 3.0f, DisplayZoomPreset.STANDARD)
        assertEquals(DeviceFormFactor.PHONE, folded.formFactor)
        assertTrue(folded.isPortrait)
        assertSpecInvariants(1080, 2520, folded)

        // Unfolded square-ish inner display (2156x1916 @ 2.75x) across all 3 presets
        val comfort = VelaDisplayProfile.computeTargetVirtualDisplay(2156, 1916, 2.75f, DisplayZoomPreset.COMFORT)
        val standard = VelaDisplayProfile.computeTargetVirtualDisplay(2156, 1916, 2.75f, DisplayZoomPreset.STANDARD)
        val compact = VelaDisplayProfile.computeTargetVirtualDisplay(2156, 1916, 2.75f, DisplayZoomPreset.COMPACT)

        listOf(comfort, standard, compact).forEach {
            assertEquals(DeviceFormFactor.FOLDABLE, it.formFactor)
            assertFalse(it.isPortrait)
            assertSpecInvariants(2156, 1916, it)
        }
        assertEquals(1440, comfort.pixelHeight)
        assertEquals(1680, standard.pixelHeight)
        assertEquals(1920, compact.pixelHeight)

        // Unfolded rotated slightly (portrait square-ish 1916x2156)
        val unfoldedPortrait = VelaDisplayProfile.computeTargetVirtualDisplay(1916, 2156, 2.75f, DisplayZoomPreset.STANDARD)
        assertEquals(DeviceFormFactor.FOLDABLE, unfoldedPortrait.formFactor)
        assertTrue(unfoldedPortrait.isPortrait)
        assertEquals(standard.pixelHeight, unfoldedPortrait.pixelWidth)
        assertEquals(standard.pixelWidth, unfoldedPortrait.pixelHeight)
        assertSpecInvariants(1916, 2156, unfoldedPortrait)
    }

    @Test
    fun tablet11InchPortraitAndLandscapeAllPresets() {
        val landW = 2560
        val landH = 1600
        val density = 2.0f

        for (preset in DisplayZoomPreset.entries) {
            val land = VelaDisplayProfile.computeTargetVirtualDisplay(landW, landH, density, preset)
            val port = VelaDisplayProfile.computeTargetVirtualDisplay(landH, landW, density, preset)
            val align = if (preset == DisplayZoomPreset.NATIVE) 2 else 16

            assertEquals(DeviceFormFactor.TABLET, land.formFactor)
            assertFalse(land.isPortrait)
            assertSpecInvariants(landW, landH, land, alignmentPx = align)

            assertEquals(DeviceFormFactor.TABLET, port.formFactor)
            assertTrue(port.isPortrait)
            assertSpecInvariants(landH, landW, port, alignmentPx = align)

            assertEquals(land.pixelWidth, port.pixelHeight)
            assertEquals(land.pixelHeight, port.pixelWidth)
        }

        val stdLand = VelaDisplayProfile.computeTargetVirtualDisplay(landW, landH, density, DisplayZoomPreset.STANDARD)
        assertEquals(2560, stdLand.pixelWidth)
        assertEquals(1600, stdLand.pixelHeight)

        val comfortLand = VelaDisplayProfile.computeTargetVirtualDisplay(landW, landH, density, DisplayZoomPreset.COMFORT)
        val compactLand = VelaDisplayProfile.computeTargetVirtualDisplay(landW, landH, density, DisplayZoomPreset.COMPACT)
        assertTrue(comfortLand.pixelHeight < stdLand.pixelHeight && stdLand.pixelHeight < compactLand.pixelHeight)
        assertEquals(3072, compactLand.pixelWidth)
        assertEquals(1920, compactLand.pixelHeight)
    }

    @Test
    fun tablet13InchPortraitAndLandscapeAllPresets() {
        val landW = 2960
        val landH = 1848
        val density = 2.0f

        val comfort = VelaDisplayProfile.computeTargetVirtualDisplay(landW, landH, density, DisplayZoomPreset.COMFORT)
        val standard = VelaDisplayProfile.computeTargetVirtualDisplay(landW, landH, density, DisplayZoomPreset.STANDARD)
        val compact = VelaDisplayProfile.computeTargetVirtualDisplay(landW, landH, density, DisplayZoomPreset.COMPACT)

        listOf(comfort, standard, compact).forEach {
            assertEquals(DeviceFormFactor.TABLET, it.formFactor)
            assertFalse(it.isPortrait)
            assertSpecInvariants(landW, landH, it)
        }
        assertTrue(comfort.pixelHeight < standard.pixelHeight && standard.pixelHeight < compact.pixelHeight)
        assertEquals(1856, standard.pixelHeight)
        assertEquals(2960, standard.pixelWidth)
        assertEquals(2224, compact.pixelHeight)
        assertEquals(3552, compact.pixelWidth)

        // Portrait 13" Tablet
        val compactPort = VelaDisplayProfile.computeTargetVirtualDisplay(landH, landW, density, DisplayZoomPreset.COMPACT)
        assertEquals(DeviceFormFactor.TABLET, compactPort.formFactor)
        assertTrue(compactPort.isPortrait)
        assertSpecInvariants(landH, landW, compactPort)
        assertEquals(2224, compactPort.pixelWidth)
        assertEquals(3552, compactPort.pixelHeight)
    }

    @Test
    fun clampsExtremeUltraWideAndCompactSplitScreenSafely() {
        // Ultra-wide 2.2:1 tablet would push compact long edge past 3840 without clamping
        val ultraWide = VelaDisplayProfile.computeTargetVirtualDisplay(3300, 1500, 2.0f, DisplayZoomPreset.COMPACT)
        assertSpecInvariants(3300, 1500, ultraWide)
        assertEquals(3840, ultraWide.pixelWidth)

        // Square split-screen window (e.g. half of foldable) enforces >= 1280 long edge while preserving 1:1
        val squareSplit = VelaDisplayProfile.computeTargetVirtualDisplay(1000, 1000, 3.0f, DisplayZoomPreset.COMFORT)
        assertSpecInvariants(1000, 1000, squareSplit)
        assertEquals(1280, squareSplit.pixelWidth)
        assertEquals(1280, squareSplit.pixelHeight)
    }

    @Test
    fun detectsMeaningfulGeometryChangesForFoldableAndSplitScreen() {
        // Small inset jitter (< 10%) should NOT trigger resize
        assertFalse(VelaDisplayProfile.hasMeaningfulGeometryChange(1260, 2800, 1260, 2680))
        // Foldable fold -> unfold (width almost doubles)
        assertTrue(VelaDisplayProfile.hasMeaningfulGeometryChange(1080, 2520, 2156, 1916))
        // Tablet full-screen -> 50% split-screen (width halves while staying landscape/portrait)
        assertTrue(VelaDisplayProfile.hasMeaningfulGeometryChange(2560, 1600, 1280, 1600))
        // Orientation flip
        assertTrue(VelaDisplayProfile.hasMeaningfulGeometryChange(1260, 2800, 2800, 1260))
    }

    @Test
    fun zoomPresetKeyRoundtripAndFallback() {
        for (preset in DisplayZoomPreset.entries) {
            assertEquals(preset, DisplayZoomPreset.fromKey(preset.key))
        }
        assertEquals(DisplayZoomPreset.STANDARD, DisplayZoomPreset.fromKey(null))
        assertEquals(DisplayZoomPreset.STANDARD, DisplayZoomPreset.fromKey("unknown"))
    }

    @Test
    fun phoneNativeProfileMatches1To1PhysicalDimensionsAndEffectivePresetPolicy() {
        // vivo V2547A 2800x1260 @ 3.0x -> exact 1:1 (2px even aligned, zero pillarbox blur)
        val landNative = VelaDisplayProfile.computeTargetVirtualDisplay(2800, 1260, 3.0f, DisplayZoomPreset.NATIVE)
        assertEquals(DeviceFormFactor.PHONE, landNative.formFactor)
        assertFalse(landNative.isPortrait)
        assertEquals(2800, landNative.pixelWidth)
        assertEquals(1260, landNative.pixelHeight)
        assertSpecInvariants(2800, 1260, landNative, alignmentPx = 2)

        val portNative = VelaDisplayProfile.computeTargetVirtualDisplay(1260, 2800, 3.0f, DisplayZoomPreset.NATIVE)
        assertEquals(DeviceFormFactor.PHONE, portNative.formFactor)
        assertTrue(portNative.isPortrait)
        assertEquals(1260, portNative.pixelWidth)
        assertEquals(2800, portNative.pixelHeight)
        assertSpecInvariants(1260, 2800, portNative, alignmentPx = 2)

        // 13" Tablet 2960x1848 @ 2.0x -> exact 2960x1848 under NATIVE
        val tabletNative = VelaDisplayProfile.computeTargetVirtualDisplay(2960, 1848, 2.0f, DisplayZoomPreset.NATIVE)
        assertEquals(DeviceFormFactor.TABLET, tabletNative.formFactor)
        assertEquals(2960, tabletNative.pixelWidth)
        assertEquals(1848, tabletNative.pixelHeight)
        assertSpecInvariants(2960, 1848, tabletNative, alignmentPx = 2)

        // STANDARD portrait phone stays STANDARD for readable desktop use
        assertEquals(
            DisplayZoomPreset.STANDARD,
            VelaDisplayProfile.resolveEffectivePreset(DisplayZoomPreset.STANDARD, 1260, 2800, 3.0f, gameModeActive = false)
        )
        // STANDARD landscape phone upgrades to NATIVE 1:1
        assertEquals(
            DisplayZoomPreset.NATIVE,
            VelaDisplayProfile.resolveEffectivePreset(DisplayZoomPreset.STANDARD, 2800, 1260, 3.0f, gameModeActive = false)
        )
        // Phone in game mode upgrades to NATIVE 1:1 even in portrait
        assertEquals(
            DisplayZoomPreset.NATIVE,
            VelaDisplayProfile.resolveEffectivePreset(DisplayZoomPreset.STANDARD, 1260, 2800, 3.0f, gameModeActive = true)
        )
        // Explicit COMFORT in landscape (non-game) stays COMFORT
        assertEquals(
            DisplayZoomPreset.COMFORT,
            VelaDisplayProfile.resolveEffectivePreset(DisplayZoomPreset.COMFORT, 2800, 1260, 3.0f, gameModeActive = false)
        )
        // Tablet stays on its chosen preset (STANDARD is already 1:1 on tablets)
        assertEquals(
            DisplayZoomPreset.STANDARD,
            VelaDisplayProfile.resolveEffectivePreset(DisplayZoomPreset.STANDARD, 2560, 1600, 2.0f, gameModeActive = true)
        )
    }

    @Test
    fun virtualDisplayResolutionModeKeyRoundtripAndCustomNormalization() {
        for (mode in VirtualDisplayResolutionMode.entries) {
            assertEquals(mode, VirtualDisplayResolutionMode.fromKey(mode.key))
        }
        assertEquals(VirtualDisplayResolutionMode.QHD_1440P, VirtualDisplayResolutionMode.fromKey(" 1440P "))
        assertEquals(VirtualDisplayResolutionMode.AUTO, VirtualDisplayResolutionMode.fromKey(null))
        assertEquals(VirtualDisplayResolutionMode.AUTO, VirtualDisplayResolutionMode.fromKey("unknown"))

        // Odd values snap to even
        assertEquals(
            CustomVirtualDisplayResolution(width = 1920, height = 1080, scale = 1),
            CustomVirtualDisplayResolution(width = 1921, height = 1081, scale = 1).normalized()
        )
        // Below minimum clamps cleanly
        assertEquals(
            CustomVirtualDisplayResolution(width = 640, height = 360, scale = 1),
            CustomVirtualDisplayResolution(width = 320, height = 100, scale = 0).normalized()
        )
        // Above maximum clamps cleanly
        assertEquals(
            CustomVirtualDisplayResolution(width = 3840, height = 2400, scale = 2),
            CustomVirtualDisplayResolution(width = 5120, height = 2880, scale = 4).normalized()
        )
        // Portrait custom resolution preserves portrait orientation and valid 200% scale
        assertEquals(
            CustomVirtualDisplayResolution(width = 1080, height = 1920, scale = 2),
            CustomVirtualDisplayResolution(width = 1081, height = 1921, scale = 2).normalized()
        )
    }

    @Test
    fun computeTargetVirtualDisplayWithOverrideSupportsAutoPresetsAndCustom() {
        val containerW = 1260
        val containerH = 2800
        val density = 3.0f

        // AUTO delegates identically to computeTargetVirtualDisplay
        val expectedAuto = VelaDisplayProfile.computeTargetVirtualDisplay(
            containerW,
            containerH,
            density,
            DisplayZoomPreset.STANDARD
        )
        val actualAuto = VelaDisplayProfile.computeTargetVirtualDisplayWithOverride(
            containerW = containerW,
            containerH = containerH,
            density = density,
            preset = DisplayZoomPreset.STANDARD,
            resolutionMode = VirtualDisplayResolutionMode.AUTO
        )
        assertEquals(expectedAuto, actualAuto)

        // All fixed gaming presets return exact 100% scale dimensions even on portrait phones
        val expectedFixed = mapOf(
            VirtualDisplayResolutionMode.HD_1080P to Triple(1920, 1080, 1),
            VirtualDisplayResolutionMode.WUXGA_1200P to Triple(1920, 1200, 1),
            VirtualDisplayResolutionMode.QHD_1440P to Triple(2560, 1440, 1),
            VirtualDisplayResolutionMode.WQXGA_1600P to Triple(2560, 1600, 1)
        )
        for ((mode, dims) in expectedFixed) {
            val spec = VelaDisplayProfile.computeTargetVirtualDisplayWithOverride(
                containerW = containerW,
                containerH = containerH,
                density = density,
                preset = DisplayZoomPreset.STANDARD,
                resolutionMode = mode
            )
            assertEquals(dims.first, spec.pixelWidth)
            assertEquals(dims.second, spec.pixelHeight)
            assertEquals(dims.third, spec.scale)
            assertFalse("Fixed landscape gaming preset must not be portrait", spec.isPortrait)
            assertEquals(DeviceFormFactor.PHONE, spec.formFactor)
        }

        // Custom portrait resolution sets isPortrait = true and preserves form factor
        val portraitCustom = VelaDisplayProfile.computeTargetVirtualDisplayWithOverride(
            containerW = 2560,
            containerH = 1600,
            density = 2.0f,
            preset = DisplayZoomPreset.STANDARD,
            resolutionMode = VirtualDisplayResolutionMode.CUSTOM,
            customResolution = CustomVirtualDisplayResolution(width = 1080, height = 1920, scale = 2)
        )
        assertEquals(1080, portraitCustom.pixelWidth)
        assertEquals(1920, portraitCustom.pixelHeight)
        assertEquals(2, portraitCustom.scale)
        assertTrue(portraitCustom.isPortrait)
        assertEquals(DeviceFormFactor.TABLET, portraitCustom.formFactor)

        // Custom odd/out-of-bounds values are normalized before returning TargetDisplaySpec
        val clampedCustom = VelaDisplayProfile.computeTargetVirtualDisplayWithOverride(
            containerW = containerW,
            containerH = containerH,
            density = density,
            preset = DisplayZoomPreset.STANDARD,
            resolutionMode = VirtualDisplayResolutionMode.CUSTOM,
            customResolution = CustomVirtualDisplayResolution(width = 4097, height = 2501, scale = 5)
        )
        assertEquals(3840, clampedCustom.pixelWidth)
        assertEquals(2400, clampedCustom.pixelHeight)
        assertEquals(2, clampedCustom.scale)
        assertFalse(clampedCustom.isPortrait)
    }
}
