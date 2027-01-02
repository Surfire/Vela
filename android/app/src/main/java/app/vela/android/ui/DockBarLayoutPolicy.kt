package app.vela.android.ui

/**
 * Dock bar action slots rendered inside the expanded Liquid Glass bottom pill.
 *
 * [EXTRA_PRIMARY] is a domain-neutral extension action slot (e.g. for downstream commercial/plugin
 * modules) so base slots like [VOICE] always preserve their canonical single-tap semantics.
 */
enum class DockActionSlot {
    DIRECT_TOUCH,
    KEYBOARD,
    VOICE,
    WINDOWS_OVERVIEW,
    SCREEN_SWITCHER,
    SHORTCUT_STRIP,
    EXTRA_PRIMARY,
    MORE
}

/**
 * Responsive Dock bar layout spec guaranteeing:
 * - Compact visual chrome (`36..42dp` icons/pills)
 * - `>= 48dp` actual interactive hit targets on every button (including collapse circle)
 * - Real width-budget slot promotion so `320dp..1200dp` screens never clip or crowd (fixing the
 *   historical `380..404dp` 6-button `405dp` overflow bug)
 * - Safe horizontal edge margins (`>= 24dp`, or larger if system cutouts/safeDrawing require) clear
 *   of Android 10+ edge-back gesture zones
 * - Single source of truth for [primarySlots] vs [overflowSlots] shared by Dock & Control Center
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
    val overflowSlots: List<DockActionSlot>,
    val pillHorizontalPaddingDp: Float = if (isNarrow) 2f else 4f,
    val pillToCollapseGapDp: Float = if (isNarrow) 4f else 8f,
    val dividerWidthDp: Float = if (isNarrow) 3f else 5f,
    val estimatedTotalWidthDp: Float = 0f
)

object DockBarLayoutPolicy {
    const val NARROW_WIDTH_THRESHOLD_DP = 380f
    const val WIDE_WIDTH_THRESHOLD_DP = 480f
    const val MIN_TOUCH_TARGET_DP = 48f
    const val SAFE_EDGE_BACK_MARGIN_DP = 24f

    private const val NARROW_PILL_HORIZONTAL_PADDING_DP = 2f
    private const val STANDARD_PILL_HORIZONTAL_PADDING_DP = 4f
    private const val NARROW_PILL_TO_COLLAPSE_GAP_DP = 4f
    private const val STANDARD_PILL_TO_COLLAPSE_GAP_DP = 8f
    // Vertical 1dp divider + horizontal padding (1dp*2 narrow, 2dp*2 standard/wide)
    private const val NARROW_DIVIDER_WIDTH_DP = 3f
    private const val STANDARD_DIVIDER_WIDTH_DP = 5f
    private const val WIDE_ITEM_SPACING_DP = 4f

    /**
     * Exact minimum horizontal footprint (in dp) for a Dock bar with [primarySlotCount] buttons
     * (`>= 48dp` each) + vertical divider before `MORE` + detached `48dp` collapse circle +
     * outer safe horizontal margins on both sides.
     *
     * Note: the divider is a direct child inside the pill `Row`, so with `N` primary buttons there
     * are `N + 1` Row children and `N` inter-child gaps of [itemSpacingDp].
     */
    fun requiredWidthDp(
        primarySlotCount: Int,
        horizontalEdgeMarginDp: Float,
        pillHorizontalPaddingDp: Float,
        pillToCollapseGapDp: Float,
        dividerWidthDp: Float,
        itemSpacingDp: Float,
        minTouchTargetDp: Float = MIN_TOUCH_TARGET_DP
    ): Float {
        val safeCount = primarySlotCount.coerceAtLeast(0)
        val rowGapCount = if (safeCount > 0) safeCount else 0
        return horizontalEdgeMarginDp * 2f +
            minTouchTargetDp + // detached collapse button
            pillToCollapseGapDp +
            pillHorizontalPaddingDp * 2f +
            dividerWidthDp +
            safeCount * minTouchTargetDp +
            rowGapCount * itemSpacingDp
    }

    fun resolve(
        availableWidthDp: Float,
        hasMultipleSwitcherTargets: Boolean,
        hasExtraPrimaryAction: Boolean = false,
        safeHorizontalInsetDp: Float = 0f
    ): DockBarLayoutSpec {
        val safeAvailableWidth = if (availableWidthDp.isFinite()) availableWidthDp.coerceAtLeast(0f) else 0f
        val safeInset = if (safeHorizontalInsetDp.isFinite()) safeHorizontalInsetDp.coerceAtLeast(0f) else 0f
        val horizontalEdgeMargin = maxOf(SAFE_EDGE_BACK_MARGIN_DP, safeInset)

        val isNarrow = safeAvailableWidth < NARROW_WIDTH_THRESHOLD_DP
        val isWide = safeAvailableWidth >= WIDE_WIDTH_THRESHOLD_DP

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
        val pillHorizontalPadding = if (isNarrow) {
            NARROW_PILL_HORIZONTAL_PADDING_DP
        } else {
            STANDARD_PILL_HORIZONTAL_PADDING_DP
        }
        val pillToCollapseGap = if (isNarrow) {
            NARROW_PILL_TO_COLLAPSE_GAP_DP
        } else {
            STANDARD_PILL_TO_COLLAPSE_GAP_DP
        }
        val dividerWidth = if (isNarrow) {
            NARROW_DIVIDER_WIDTH_DP
        } else {
            STANDARD_DIVIDER_WIDTH_DP
        }

        // Canonical visual order inside the pill:
        // Left anchors (Pointer, Keyboard) -> Voice -> Windows Overview -> Switcher -> Shortcuts -> Extra -> Divider -> More
        val allOrdered = buildList {
            add(DockActionSlot.DIRECT_TOUCH)
            add(DockActionSlot.KEYBOARD)
            add(DockActionSlot.VOICE)
            add(DockActionSlot.WINDOWS_OVERVIEW)
            if (hasMultipleSwitcherTargets) {
                add(DockActionSlot.SCREEN_SWITCHER)
            }
            add(DockActionSlot.SHORTCUT_STRIP)
            if (hasExtraPrimaryAction) {
                add(DockActionSlot.EXTRA_PRIMARY)
            }
            add(DockActionSlot.MORE)
        }

        // 4 non-negotiable core anchors (299dp narrow / 309dp standard, always fits 320dp+):
        val coreAnchors = listOf(
            DockActionSlot.DIRECT_TOUCH,
            DockActionSlot.KEYBOARD,
            DockActionSlot.WINDOWS_OVERVIEW,
            DockActionSlot.MORE
        )

        // Remaining candidates promoted strictly by task frequency & ergonomics until real width budget fills:
        val promotionOrder = buildList {
            add(DockActionSlot.VOICE)
            if (hasMultipleSwitcherTargets) {
                add(DockActionSlot.SCREEN_SWITCHER)
            }
            add(DockActionSlot.SHORTCUT_STRIP)
            if (hasExtraPrimaryAction) {
                add(DockActionSlot.EXTRA_PRIMARY)
            }
        }

        val selected = LinkedHashSet<DockActionSlot>(allOrdered.size).apply {
            addAll(coreAnchors)
        }

        // First fit as many slots as possible using zero extra inter-button gap (each slot already has 48dp touch target)
        for (candidate in promotionOrder) {
            val nextCount = selected.size + 1
            val neededDp = requiredWidthDp(
                primarySlotCount = nextCount,
                horizontalEdgeMarginDp = horizontalEdgeMargin,
                pillHorizontalPaddingDp = pillHorizontalPadding,
                pillToCollapseGapDp = pillToCollapseGap,
                dividerWidthDp = dividerWidth,
                itemSpacingDp = 0f
            )
            if (neededDp <= safeAvailableWidth + 0.01f) {
                selected.add(candidate)
            } else {
                break
            }
        }

        // Only add wide breathing spacing (4dp) when all chosen slots still fit strictly inside availableWidthDp.
        val wideSpacedWidth = requiredWidthDp(
            primarySlotCount = selected.size,
            horizontalEdgeMarginDp = horizontalEdgeMargin,
            pillHorizontalPaddingDp = pillHorizontalPadding,
            pillToCollapseGapDp = pillToCollapseGap,
            dividerWidthDp = dividerWidth,
            itemSpacingDp = WIDE_ITEM_SPACING_DP
        )
        val itemSpacing = if (isWide && wideSpacedWidth <= safeAvailableWidth + 0.01f) {
            WIDE_ITEM_SPACING_DP
        } else {
            0f
        }

        val estimatedTotalWidth = requiredWidthDp(
            primarySlotCount = selected.size,
            horizontalEdgeMarginDp = horizontalEdgeMargin,
            pillHorizontalPaddingDp = pillHorizontalPadding,
            pillToCollapseGapDp = pillToCollapseGap,
            dividerWidthDp = dividerWidth,
            itemSpacingDp = itemSpacing
        )

        val primarySlots = allOrdered.filter { it in selected }
        val overflowSlots = allOrdered.filter { it !in selected }

        return DockBarLayoutSpec(
            isNarrow = isNarrow,
            isWide = isWide,
            visualButtonSizeDp = visualButtonSize,
            iconSizeDp = iconSize,
            minTouchTargetDp = MIN_TOUCH_TARGET_DP,
            collapseVisualSizeDp = collapseVisual,
            horizontalEdgeMarginDp = horizontalEdgeMargin,
            itemSpacingDp = itemSpacing,
            primarySlots = primarySlots,
            overflowSlots = overflowSlots,
            pillHorizontalPaddingDp = pillHorizontalPadding,
            pillToCollapseGapDp = pillToCollapseGap,
            dividerWidthDp = dividerWidth,
            estimatedTotalWidthDp = estimatedTotalWidth
        )
    }
}
