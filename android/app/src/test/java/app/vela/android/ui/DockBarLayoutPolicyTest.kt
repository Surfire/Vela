package app.vela.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DockBarLayoutPolicyTest {

    @Test
    fun widthMatrixFrom320To1200DpNeverOverflowsAndGuarantees48DpTargets() {
        val widths = listOf(320f, 340f, 360f, 379f, 380f, 390f, 404f, 405f, 412f, 453f, 480f, 600f, 900f, 1200f)
        for (width in widths) {
            for (multiTarget in listOf(false, true)) {
                for (hasExtra in listOf(false, true)) {
                    val spec = DockBarLayoutPolicy.resolve(
                        availableWidthDp = width,
                        hasMultipleSwitcherTargets = multiTarget,
                        hasExtraPrimaryAction = hasExtra
                    )
                    assertTrue("minTouchTargetDp >= 48 at width=$width", spec.minTouchTargetDp >= 48f)
                    assertTrue("visualButtonSizeDp in 36..42 at width=$width", spec.visualButtonSizeDp in 36f..42f)
                    assertTrue("horizontalEdgeMarginDp >= 24 at width=$width", spec.horizontalEdgeMarginDp >= 24f)

                    // Real rendered horizontal footprint MUST fit strictly within availableWidthDp
                    val recomputedWidth = DockBarLayoutPolicy.requiredWidthDp(
                        primarySlotCount = spec.primarySlots.size,
                        horizontalEdgeMarginDp = spec.horizontalEdgeMarginDp,
                        pillHorizontalPaddingDp = spec.pillHorizontalPaddingDp,
                        pillToCollapseGapDp = spec.pillToCollapseGapDp,
                        dividerWidthDp = spec.dividerWidthDp,
                        itemSpacingDp = spec.itemSpacingDp,
                        minTouchTargetDp = spec.minTouchTargetDp
                    )
                    assertEquals(recomputedWidth, spec.estimatedTotalWidthDp, 0.01f)
                    assertTrue(
                        "Dock width ($recomputedWidth dp, ${spec.primarySlots.size} slots) must fit $width dp " +
                            "(multi=$multiTarget extra=$hasExtra)",
                        recomputedWidth <= width + 0.01f
                    )

                    // Primary and overflow must be strictly disjoint and cover all active slots with zero duplicates
                    val union = spec.primarySlots + spec.overflowSlots
                    assertEquals(
                        "Duplicate slot at width=$width multi=$multiTarget extra=$hasExtra",
                        union.size,
                        union.toSet().size
                    )
                    assertTrue(DockActionSlot.DIRECT_TOUCH in spec.primarySlots)
                    assertTrue(DockActionSlot.KEYBOARD in spec.primarySlots)
                    assertTrue(DockActionSlot.WINDOWS_OVERVIEW in spec.primarySlots)
                    assertEquals(DockActionSlot.MORE, spec.primarySlots.last())
                    assertFalse(DockActionSlot.MORE in spec.overflowSlots)

                    // SCREEN_SWITCHER appears iff multiTarget; EXTRA_PRIMARY appears iff hasExtra
                    assertEquals(multiTarget, DockActionSlot.SCREEN_SWITCHER in union)
                    assertEquals(hasExtra, DockActionSlot.EXTRA_PRIMARY in union)
                }
            }
        }
    }

    @Test
    fun fixes380To404DpOverflowMathBugAndPromotesSixthSlotAt405Dp() {
        // 320dp: strictly 4 primary targets (299dp <= 320dp)
        val w320 = DockBarLayoutPolicy.resolve(availableWidthDp = 320f, hasMultipleSwitcherTargets = true)
        assertTrue(w320.isNarrow)
        assertEquals(
            listOf(
                DockActionSlot.DIRECT_TOUCH,
                DockActionSlot.KEYBOARD,
                DockActionSlot.WINDOWS_OVERVIEW,
                DockActionSlot.MORE
            ),
            w320.primarySlots
        )
        assertEquals(
            listOf(
                DockActionSlot.VOICE,
                DockActionSlot.SCREEN_SWITCHER,
                DockActionSlot.SHORTCUT_STRIP
            ),
            w320.overflowSlots
        )

        // 360dp, 379dp, 380dp, 390dp, 404dp: 6 slots need 405dp, so strictly 5 primary slots fit
        // (promoting VOICE without overflowing 380..404dp phones!)
        for (width in listOf(360f, 379f, 380f, 390f, 404f)) {
            val spec = DockBarLayoutPolicy.resolve(availableWidthDp = width, hasMultipleSwitcherTargets = true)
            assertEquals(
                "width=$width must fit exactly 5 primary slots (405dp needed for 6)",
                listOf(
                    DockActionSlot.DIRECT_TOUCH,
                    DockActionSlot.KEYBOARD,
                    DockActionSlot.VOICE,
                    DockActionSlot.WINDOWS_OVERVIEW,
                    DockActionSlot.MORE
                ),
                spec.primarySlots
            )
            assertEquals(
                listOf(DockActionSlot.SCREEN_SWITCHER, DockActionSlot.SHORTCUT_STRIP),
                spec.overflowSlots
            )
            assertTrue("estimated width ${spec.estimatedTotalWidthDp} <= $width", spec.estimatedTotalWidthDp <= width)
        }

        // 405dp & 412dp: exact 6-slot threshold (405dp) unlocks 6th primary slot cleanly
        for (width in listOf(405f, 412f)) {
            val multi = DockBarLayoutPolicy.resolve(availableWidthDp = width, hasMultipleSwitcherTargets = true)
            assertEquals(6, multi.primarySlots.size)
            assertEquals(405f, multi.estimatedTotalWidthDp, 0.01f)
            assertTrue(DockActionSlot.SCREEN_SWITCHER in multi.primarySlots)
            assertEquals(listOf(DockActionSlot.SHORTCUT_STRIP), multi.overflowSlots)

            val single = DockBarLayoutPolicy.resolve(availableWidthDp = width, hasMultipleSwitcherTargets = false)
            assertEquals(6, single.primarySlots.size)
            assertTrue(DockActionSlot.SHORTCUT_STRIP in single.primarySlots)
            assertTrue(single.overflowSlots.isEmpty())
        }
    }

    @Test
    fun extraPrimaryExtensionSlotNeverHijacksVoiceAndPromotesCleanlyWhenSpaceAllows() {
        // On 390dp phone with extra primary action: VOICE stays primary, EXTRA_PRIMARY overflows cleanly
        val phone390 = DockBarLayoutPolicy.resolve(
            availableWidthDp = 390f,
            hasMultipleSwitcherTargets = true,
            hasExtraPrimaryAction = true
        )
        assertTrue(DockActionSlot.VOICE in phone390.primarySlots)
        assertFalse(DockActionSlot.EXTRA_PRIMARY in phone390.primarySlots)
        assertTrue(DockActionSlot.EXTRA_PRIMARY in phone390.overflowSlots)

        // On 453dp single-target with extra primary action: all 7 slots fit (including VOICE & EXTRA_PRIMARY)
        val midSingle = DockBarLayoutPolicy.resolve(
            availableWidthDp = 453f,
            hasMultipleSwitcherTargets = false,
            hasExtraPrimaryAction = true
        )
        assertTrue(DockActionSlot.VOICE in midSingle.primarySlots)
        assertTrue(DockActionSlot.EXTRA_PRIMARY in midSingle.primarySlots)
        assertTrue(midSingle.overflowSlots.isEmpty())

        // On 600dp & 900dp wide screens: all 8 slots (including SCREEN_SWITCHER + EXTRA_PRIMARY) fit with 4dp spacing
        for (width in listOf(600f, 900f)) {
            val wide = DockBarLayoutPolicy.resolve(
                availableWidthDp = width,
                hasMultipleSwitcherTargets = true,
                hasExtraPrimaryAction = true
            )
            assertTrue(wide.isWide)
            assertEquals(8, wide.primarySlots.size)
            assertEquals(4f, wide.itemSpacingDp, 0.01f)
            assertTrue(DockActionSlot.VOICE in wide.primarySlots)
            assertTrue(DockActionSlot.EXTRA_PRIMARY in wide.primarySlots)
            assertTrue(wide.overflowSlots.isEmpty())
            assertTrue(wide.estimatedTotalWidthDp <= width)
        }
    }

    @Test
    fun safeHorizontalInsetExpandsEdgeMarginAndPreventsCutoutOverflow() {
        // 412dp screen with 44dp horizontal cutout/safeDrawing inset on each side ->
        // margins take 88dp instead of 48dp (+40dp), dropping 6th slot cleanly to overflow.
        val cutoutSpec = DockBarLayoutPolicy.resolve(
            availableWidthDp = 412f,
            hasMultipleSwitcherTargets = true,
            safeHorizontalInsetDp = 44f
        )
        assertEquals(44f, cutoutSpec.horizontalEdgeMarginDp, 0.01f)
        assertEquals(5, cutoutSpec.primarySlots.size)
        assertTrue(cutoutSpec.estimatedTotalWidthDp <= 412f)
    }
}
