package app.vela.android.ui

/**
 * Dock bar action slots rendered inside the expanded Liquid Glass bottom pill.
 */
enum class DockActionSlot {
    DIRECT_TOUCH,
    KEYBOARD,
    VOICE,
    WINDOWS_OVERVIEW,
    SCREEN_SWITCHER,
    SHORTCUT_STRIP,
    MORE
}

/**
 * Responsive Dock bar layout spec guaranteeing:
 * - Compact visual chrome (`36..42dp` icons/pills)
 * - `>= 48dp` actual interactive hit targets on every button (including collapse circle)
 * - Clean reduction of crowded side-by-side items on narrow screens (`< 380dp`)
 * - Safe horizontal edge margins (`>= 20dp`) clear of Android 10+ edge-back gesture zones
 */
data class DockBarLayoutSpec(
    val isNarrow: Boolean,
    val isWide: Boolean,
    val visualButtonSizeDp: Float,
    val iconSizeDp: Float,
    val minTouchTargetDp: Float,
    val collapseVisualSizeDp: Float,
    val horizontalEdgeMarginDp: Float,
    val itemSpacingDp: Float,
    val primarySlots: List<DockActionSlot>,
    val overflowSlots: List<DockActionSlot>
)

object DockBarLayoutPolicy {
    const val NARROW_WIDTH_THRESHOLD_DP = 380f
    const val WIDE_WIDTH_THRESHOLD_DP = 480f
    const val MIN_TOUCH_TARGET_DP = 48f
    const val SAFE_EDGE_BACK_MARGIN_DP = 24f

    fun resolve(
        availableWidthDp: Float,
        hasMultipleSwitcherTargets: Boolean
    ): DockBarLayoutSpec {
        val isNarrow = availableWidthDp < NARROW_WIDTH_THRESHOLD_DP
        val isWide = availableWidthDp >= WIDE_WIDTH_THRESHOLD_DP

        val visualButtonSize = when {
            isNarrow -> 36f
            isWide -> 42f
            else -> 40f
        }
        val iconSize = if (isNarrow) 18f else 20f
        val collapseVisual = when {
            isNarrow -> 40f
            isWide -> 44f
            else -> 42f
        }
        val itemSpacing = when {
            isNarrow -> 0f
            isWide -> 4f
            else -> 0f
        }

        val allOrdered = buildList {
            add(DockActionSlot.DIRECT_TOUCH)
            add(DockActionSlot.KEYBOARD)
            add(DockActionSlot.VOICE)
            add(DockActionSlot.WINDOWS_OVERVIEW)
            if (hasMultipleSwitcherTargets) {
                add(DockActionSlot.SCREEN_SWITCHER)
            }
            add(DockActionSlot.SHORTCUT_STRIP)
            add(DockActionSlot.MORE)
        }

        val primarySlots = when {
            isNarrow -> {
                // Narrow screens (< 380dp): strictly cap to 4 side-by-side 48dp targets inside the
                // pill (+ 48dp collapse = 240dp + safe edge margins <= 320dp) so targets never crowd
                // or intrude into Android 10+ edge-back zones.
                if (hasMultipleSwitcherTargets) {
                    listOf(
                        DockActionSlot.DIRECT_TOUCH,
                        DockActionSlot.KEYBOARD,
                        DockActionSlot.SCREEN_SWITCHER,
                        DockActionSlot.MORE
                    )
                } else {
                    listOf(
                        DockActionSlot.DIRECT_TOUCH,
                        DockActionSlot.KEYBOARD,
                        DockActionSlot.WINDOWS_OVERVIEW,
                        DockActionSlot.MORE
                    )
                }
            }
            isWide -> allOrdered
            else -> {
                // Standard portrait phone (380..479dp): up to 6 side-by-side 48dp targets fit cleanly.
                // When multiple hosts/displays exist, promote 1-tap SCREEN_SWITCHER onto the dock
                // and move SHORTCUT_STRIP to the More sheet quick actions so nothing is crowded.
                if (hasMultipleSwitcherTargets) {
                    listOf(
                        DockActionSlot.DIRECT_TOUCH,
                        DockActionSlot.KEYBOARD,
                        DockActionSlot.VOICE,
                        DockActionSlot.WINDOWS_OVERVIEW,
                        DockActionSlot.SCREEN_SWITCHER,
                        DockActionSlot.MORE
                    )
                } else {
                    listOf(
                        DockActionSlot.DIRECT_TOUCH,
                        DockActionSlot.KEYBOARD,
                        DockActionSlot.VOICE,
                        DockActionSlot.WINDOWS_OVERVIEW,
                        DockActionSlot.SHORTCUT_STRIP,
                        DockActionSlot.MORE
                    )
                }
            }
        }

        val primarySet = primarySlots.toSet()
        val overflowSlots = allOrdered.filter { it !in primarySet }

        return DockBarLayoutSpec(
            isNarrow = isNarrow,
            isWide = isWide,
            visualButtonSizeDp = visualButtonSize,
            iconSizeDp = iconSize,
            minTouchTargetDp = MIN_TOUCH_TARGET_DP,
            collapseVisualSizeDp = collapseVisual,
            horizontalEdgeMarginDp = SAFE_EDGE_BACK_MARGIN_DP,
            itemSpacingDp = itemSpacing,
            primarySlots = primarySlots,
            overflowSlots = overflowSlots
        )
    }
}
