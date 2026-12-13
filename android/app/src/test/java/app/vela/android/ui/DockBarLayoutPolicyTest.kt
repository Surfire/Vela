package app.vela.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DockBarLayoutPolicyTest {

    @Test
    fun narrowScreensAlwaysKeepWindowsOverviewPrimaryAndMoveScreenSwitcherToOverflow() {
        val narrowWidths = listOf(320f, 340f, 360f, 379f)
        for (width in narrowWidths) {
            for (multiTarget in listOf(false, true)) {
                val spec = DockBarLayoutPolicy.resolve(
                    availableWidthDp = width,
                    hasMultipleSwitcherTargets = multiTarget
                )
                assertTrue("width=$width should be narrow", spec.isNarrow)
                assertFalse("width=$width should not be wide", spec.isWide)
                assertTrue(spec.minTouchTargetDp >= 48f)
                assertTrue(spec.visualButtonSizeDp in 36f..42f)
                assertTrue(spec.horizontalEdgeMarginDp >= 24f)
                assertEquals(
                    listOf(
                        DockActionSlot.DIRECT_TOUCH,
                        DockActionSlot.KEYBOARD,
                        DockActionSlot.WINDOWS_OVERVIEW,
                        DockActionSlot.MORE
                    ),
                    spec.primarySlots
                )
                assertTrue(
                    "WINDOWS_OVERVIEW must stay primary at width=$width multi=$multiTarget",
                    DockActionSlot.WINDOWS_OVERVIEW in spec.primarySlots
                )
                assertTrue(DockActionSlot.VOICE in spec.overflowSlots)
                assertTrue(DockActionSlot.SHORTCUT_STRIP in spec.overflowSlots)
                if (multiTarget) {
                    assertFalse(DockActionSlot.SCREEN_SWITCHER in spec.primarySlots)
                    assertTrue(
                        "SCREEN_SWITCHER must overflow on narrow width=$width",
                        DockActionSlot.SCREEN_SWITCHER in spec.overflowSlots
                    )
                } else {
                    assertFalse(DockActionSlot.SCREEN_SWITCHER in spec.overflowSlots)
                }

                // Verify total horizontal footprint fits even 320dp phones including safe edge margins & collapse button
                val totalMinWidth = spec.horizontalEdgeMarginDp * 2f +
                    spec.primarySlots.size * spec.minTouchTargetDp +
                    spec.minTouchTargetDp + // collapse button
                    12f // pill padding + gap
                assertTrue("Narrow dock width ($totalMinWidth dp) must fit $width dp", totalMinWidth <= width)
            }
        }
    }

    @Test
    fun windowsOverviewStaysPrimaryAcrossAllWidthsRegardlessOfSwitcherTargets() {
        val allWidths = listOf(320f, 360f, 379f, 412f, 600f)
        for (width in allWidths) {
            for (multiTarget in listOf(false, true)) {
                val spec = DockBarLayoutPolicy.resolve(
                    availableWidthDp = width,
                    hasMultipleSwitcherTargets = multiTarget
                )
                assertTrue(
                    "WINDOWS_OVERVIEW must be in primarySlots for width=$width multi=$multiTarget",
                    DockActionSlot.WINDOWS_OVERVIEW in spec.primarySlots
                )
                assertFalse(
                    "WINDOWS_OVERVIEW must never overflow for width=$width multi=$multiTarget",
                    DockActionSlot.WINDOWS_OVERVIEW in spec.overflowSlots
                )
            }
        }
    }

    @Test
    fun standardAndWideScreensExposeOneTapSwitcherAndKeepCompactVisualChrome() {
        val standardMulti = DockBarLayoutPolicy.resolve(
            availableWidthDp = 412f,
            hasMultipleSwitcherTargets = true
        )
        assertFalse(standardMulti.isNarrow)
        assertFalse(standardMulti.isWide)
        assertEquals(6, standardMulti.primarySlots.size)
        assertTrue(DockActionSlot.WINDOWS_OVERVIEW in standardMulti.primarySlots)
        assertTrue(DockActionSlot.SCREEN_SWITCHER in standardMulti.primarySlots)
        assertTrue(DockActionSlot.SHORTCUT_STRIP in standardMulti.overflowSlots)
        assertTrue(standardMulti.minTouchTargetDp >= 48f)
        assertTrue(standardMulti.visualButtonSizeDp in 36f..42f)

        val standardSingle = DockBarLayoutPolicy.resolve(
            availableWidthDp = 412f,
            hasMultipleSwitcherTargets = false
        )
        assertEquals(6, standardSingle.primarySlots.size)
        assertTrue(DockActionSlot.WINDOWS_OVERVIEW in standardSingle.primarySlots)
        assertTrue(DockActionSlot.SHORTCUT_STRIP in standardSingle.primarySlots)
        assertTrue(standardSingle.overflowSlots.isEmpty())

        val wideMulti = DockBarLayoutPolicy.resolve(
            availableWidthDp = 600f,
            hasMultipleSwitcherTargets = true
        )
        assertTrue(wideMulti.isWide)
        assertEquals(7, wideMulti.primarySlots.size)
        assertTrue(DockActionSlot.WINDOWS_OVERVIEW in wideMulti.primarySlots)
        assertTrue(DockActionSlot.SCREEN_SWITCHER in wideMulti.primarySlots)
        assertTrue(wideMulti.overflowSlots.isEmpty())
        assertTrue(wideMulti.minTouchTargetDp >= 48f)
        assertTrue(wideMulti.visualButtonSizeDp in 36f..42f)
    }
}
