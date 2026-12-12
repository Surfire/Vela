package app.vela.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DockBarLayoutPolicyTest {

    @Test
    fun narrowScreensReduceCrowdedItemsWhileGuaranteeing48dpHitTargetsAndEdgeMargins() {
        val narrowMulti = DockBarLayoutPolicy.resolve(
            availableWidthDp = 340f,
            hasMultipleSwitcherTargets = true
        )
        assertTrue(narrowMulti.isNarrow)
        assertFalse(narrowMulti.isWide)
        assertTrue(narrowMulti.minTouchTargetDp >= 48f)
        assertTrue(narrowMulti.visualButtonSizeDp in 36f..42f)
        assertTrue(narrowMulti.horizontalEdgeMarginDp >= 24f)
        assertEquals(4, narrowMulti.primarySlots.size)
        assertTrue(DockActionSlot.SCREEN_SWITCHER in narrowMulti.primarySlots)
        assertTrue(DockActionSlot.VOICE in narrowMulti.overflowSlots)
        assertTrue(DockActionSlot.SHORTCUT_STRIP in narrowMulti.overflowSlots)

        // Verify total horizontal footprint fits 340dp including both safe edge-back margins and collapse button
        val totalMinWidth = narrowMulti.horizontalEdgeMarginDp * 2f +
            narrowMulti.primarySlots.size * narrowMulti.minTouchTargetDp +
            narrowMulti.minTouchTargetDp + // collapse button
            12f // pill padding + gap
        assertTrue("Narrow dock width ($totalMinWidth dp) must fit 340dp", totalMinWidth <= 340f)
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
        assertTrue(DockActionSlot.SCREEN_SWITCHER in standardMulti.primarySlots)
        assertTrue(standardMulti.minTouchTargetDp >= 48f)
        assertTrue(standardMulti.visualButtonSizeDp in 36f..42f)

        val wideMulti = DockBarLayoutPolicy.resolve(
            availableWidthDp = 640f,
            hasMultipleSwitcherTargets = true
        )
        assertTrue(wideMulti.isWide)
        assertEquals(7, wideMulti.primarySlots.size)
        assertTrue(wideMulti.overflowSlots.isEmpty())
        assertTrue(wideMulti.minTouchTargetDp >= 48f)
        assertTrue(wideMulti.visualButtonSizeDp in 36f..42f)
    }
}
