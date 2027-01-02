package app.vela.android.ui

import android.content.SharedPreferences
import app.vela.android.session.HostDisplayOption
import app.vela.android.session.HostSlotStatus
import app.vela.android.session.SessionHostSummary
import app.vela.android.session.SessionUiState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CollapsedHandleGestureTest {

    private val thresholds = CollapsedHandleGestureThresholds.forDensity(density = 1f)

    @Test
    fun anyReleaseBeforeDragWithMovementBelowSlopExpandsDockWithZeroDeadZone() {
        val sm = CollapsedHandleGestureStateMachine(thresholds)

        // Short clean tap (<12dp, 180ms) -> TapExpandDock
        sm.onPointerDown(500f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        val tapRes = sm.onPointerUp(504f, 978f, timeMs = 1180L, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(CollapsedHandleGestureEvent.TapExpandDock, tapRes)
        assertEquals(CollapsedHandleGestureMode.IDLE, sm.mode)

        // Former 400..450ms dead zone (400ms, 410ms, 449ms before drag starts) -> MUST still emit TapExpandDock!
        for (holdMs in listOf(400L, 410L, 449L)) {
            sm.onPointerDown(500f, 980f, timeMs = 2000L, edge = DockHandleEdge.BOTTOM)
            val deadZoneRes = sm.onPointerUp(
                501f,
                980f,
                timeMs = 2000L + holdMs,
                containerWidth = 1000f,
                containerHeight = 1000f
            )
            assertEquals("Hold ${holdMs}ms before drag must expand dock", CollapsedHandleGestureEvent.TapExpandDock, deadZoneRes)
            assertEquals(CollapsedHandleGestureMode.IDLE, sm.mode)
        }

        // Moving >= tapSlopPx without crossing a swipe threshold still cancels cleanly (not tap)
        sm.onPointerDown(500f, 980f, timeMs = 3000L, edge = DockHandleEdge.BOTTOM)
        val movedRes = sm.onPointerUp(515f, 970f, timeMs = 3100L, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(CollapsedHandleGestureEvent.Cancelled, movedRes)
    }

    @Test
    fun quickSwitcherSnapshotFreezesTargetIdentityAgainstMidScrubDisconnectOrReorder() {
        val displayA1 = QuickSwitcherItem.DisplayItem("mac-1", "primary", "主屏", isActive = true, isVirtual = false, isPrimary = true)
        val displayA2 = QuickSwitcherItem.DisplayItem("mac-1", "virtual", "虚拟副屏", isActive = false, isVirtual = true)
        val hostB = QuickSwitcherItem.HostItem("win-1", "Windows PC", "windows", HostSlotStatus.WARM_STANDBY, isActive = false)
        val hostC = QuickSwitcherItem.HostItem("mac-2", "Mac Studio", "macos", HostSlotStatus.SAVED, isActive = false)

        val initialItems = listOf(displayA1, displayA2, hostB, hostC)
        val snapshot = QuickSwitcherGestureSnapshot(generation = 7L, items = initialItems)
        assertEquals(7L, snapshot.generation)
        assertEquals(0, snapshot.initialActiveIndex)

        // 1. Mid-scrub reorder / earlier item disappears: frozen index 2 (win-1) shifts to live index 1 ->
        //    MUST still resolve exact win-1 instead of switching to adjacent mac-2!
        val reorderedLive = listOf(displayA1, hostB, hostC)
        val resolvedAfterShift = snapshot.resolveCommittedTarget(selectedIndex = 2, liveItems = reorderedLive)
        assertEquals(hostB, resolvedAfterShift)

        // 2. Mid-scrub disconnect: target display (mac-1:virtual) vanishes from live items ->
        //    MUST return null (clean cancel), NEVER switch to adjacent win-1!
        val disconnectedLive = listOf(displayA1, hostB, hostC)
        assertNull(snapshot.resolveCommittedTarget(selectedIndex = 1, liveItems = disconnectedLive))

        // 3. Target host degrades from DisplayItem("mac-1", "virtual") to HostItem("mac-1") ->
        //    displayId mismatch returns null (clean cancel)
        val degradedLive = listOf(
            QuickSwitcherItem.HostItem("mac-1", "MacBook Pro", "macos", HostSlotStatus.DISCONNECTED, isActive = false),
            hostB
        )
        assertNull(snapshot.resolveCommittedTarget(selectedIndex = 1, liveItems = degradedLive))

        // 4. Cancel zone (selectedIndex == null) returns null
        assertNull(snapshot.resolveCommittedTarget(selectedIndex = null, liveItems = initialItems))
    }

    @Test
    fun dockedHandleCenterAndSnapRespectSystemGestureSafeInsetsOnSideEdges() {
        val safeInsets = HandleEdgeSafeInsetsPx(left = 36f, top = 48f, right = 40f, bottom = 32f)

        // LEFT edge handle clears 36px system edge-back strip without systemGestureExclusion()
        val (leftX, leftY) = computeDockedHandleCenter(
            anchor = DockHandleAnchor(DockHandleEdge.LEFT, 0.5f),
            containerWidthPx = 400f,
            containerHeightPx = 800f,
            hitWidthPx = 48f,
            hitHeightPx = 96f,
            minEdgeMarginPx = 4f,
            safeInsetsPx = safeInsets
        )
        assertEquals(36f + 24f, leftX, 0.01f)
        assertEquals(400f, leftY, 0.01f)

        // RIGHT edge handle clears 40px system edge-back strip
        val (rightX, _) = computeDockedHandleCenter(
            anchor = DockHandleAnchor(DockHandleEdge.RIGHT, 0.5f),
            containerWidthPx = 400f,
            containerHeightPx = 800f,
            hitWidthPx = 48f,
            hitHeightPx = 96f,
            minEdgeMarginPx = 4f,
            safeInsetsPx = safeInsets
        )
        assertEquals(400f - 40f - 24f, rightX, 0.01f)

        // Snap on LEFT edge clamps Y away from large top/bottom safe insets
        val largeVertInsets = HandleEdgeSafeInsetsPx(top = 240f, bottom = 240f)
        val snappedLeft = snapAnchorToEdge(
            centerX = 10f,
            centerY = 100f,
            containerWidth = 400f,
            containerHeight = 800f,
            safeInsetsPx = largeVertInsets
        )
        assertEquals(DockHandleEdge.LEFT, snappedLeft.edge)
        assertEquals(0.30f, snappedLeft.ratio, 0.001f)
    }

    @Test
    fun longPressDragSnapsToNearestEdgeSafeZonesAndPersistsPortraitLandscapeSeparately() {
        val sm = CollapsedHandleGestureStateMachine(thresholds)

        // Enter reposition drag after 450ms with <12dp jitter
        sm.onPointerDown(500f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        assertEquals(CollapsedHandleGestureEvent.None, sm.onLongPressTimeout(1400L))
        assertEquals(CollapsedHandleGestureEvent.EnteredRepositionDrag, sm.onLongPressTimeout(1450L))
        assertEquals(CollapsedHandleGestureMode.DRAGGING_REPOSITION, sm.mode)

        // Drag near far-left top corner -> snaps to LEFT with ratio clamped >= 0.20
        val moveEv = sm.onPointerMove(12f, 50f, initialIndex = 0, stepPx = 104f, itemCount = 3)
        assertEquals(CollapsedHandleGestureEvent.DragMoved(12f, 50f), moveEv)
        val commitLeft = sm.onPointerUp(12f, 50f, timeMs = 1700L, containerWidth = 1000f, containerHeight = 1000f)
        assertTrue(commitLeft is CollapsedHandleGestureEvent.RepositionCommitted)
        val leftAnchor = (commitLeft as CollapsedHandleGestureEvent.RepositionCommitted).anchor
        assertEquals(DockHandleEdge.LEFT, leftAnchor.edge)
        assertEquals(DockHandleAnchor.VERTICAL_MIN_RATIO, leftAnchor.ratio, 0.001f)

        // Verify all 4 edges + clamping bounds directly
        val topSnap = snapAnchorToEdge(centerX = 950f, centerY = 10f, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(DockHandleEdge.TOP, topSnap.edge)
        assertEquals(DockHandleAnchor.HORIZONTAL_MAX_RATIO, topSnap.ratio, 0.001f)

        val rightSnap = snapAnchorToEdge(centerX = 985f, centerY = 920f, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(DockHandleEdge.RIGHT, rightSnap.edge)
        assertEquals(DockHandleAnchor.VERTICAL_MAX_RATIO, rightSnap.ratio, 0.001f)

        val bottomSnap = snapAnchorToEdge(centerX = 40f, centerY = 990f, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(DockHandleEdge.BOTTOM, bottomSnap.edge)
        assertEquals(DockHandleAnchor.HORIZONTAL_MIN_RATIO, bottomSnap.ratio, 0.001f)

        // Separate Portrait vs Landscape persistence in VelaAppPrefs
        val prefs = InMemorySharedPreferences()
        DockHandleAnchor.save(prefs, isPortrait = true, anchor = DockHandleAnchor(DockHandleEdge.RIGHT, 0.42f))
        DockHandleAnchor.save(prefs, isPortrait = false, anchor = DockHandleAnchor(DockHandleEdge.TOP, 0.72f))

        val loadedPortrait = DockHandleAnchor.load(prefs, isPortrait = true)
        val loadedLandscape = DockHandleAnchor.load(prefs, isPortrait = false)
        assertEquals(DockHandleEdge.RIGHT, loadedPortrait.edge)
        assertEquals(0.42f, loadedPortrait.ratio, 0.001f)
        assertEquals(DockHandleEdge.TOP, loadedLandscape.edge)
        assertEquals(0.72f, loadedLandscape.ratio, 0.001f)
    }

    @Test
    fun alongEdgeSwipeSwitchesSpaceOnAllFourEdges() {
        val sm = CollapsedHandleGestureStateMachine(thresholds)

        // Bottom edge: swipe left (>36dp) -> +1
        sm.onPointerDown(500f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        val leftSwipe = sm.onPointerMove(460f, 976f, initialIndex = 1, stepPx = 104f, itemCount = 3)
        assertEquals(CollapsedHandleGestureEvent.SwitchSpace(+1), leftSwipe)
        // Further movement during same gesture does not double-fire
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerMove(400f, 975f, initialIndex = 1, stepPx = 104f, itemCount = 3)
        )
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerUp(400f, 975f, timeMs = 1150L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // Left edge: swipe down (>36dp) -> -1
        sm.onPointerDown(16f, 500f, timeMs = 2000L, edge = DockHandleEdge.LEFT)
        val downSwipe = sm.onPointerMove(22f, 545f, initialIndex = 1, stepPx = 104f, itemCount = 3)
        assertEquals(CollapsedHandleGestureEvent.SwitchSpace(-1), downSwipe)
        sm.onPointerUp(22f, 545f, timeMs = 2120L, containerWidth = 1000f, containerHeight = 1000f)
    }

    @Test
    fun relativeScrubAnchorsAtCurrentActiveIndexAndFollowsThumbContinuously() {
        val portraitStep = thresholds.scrubStepPx(isLandscape = false)
        val landscapeStep = thresholds.scrubStepPx(isLandscape = true)
        assertEquals(CollapsedHandleGestureThresholds.SCRUB_STEP_PORTRAIT_DP, portraitStep, 0.001f)
        assertEquals(CollapsedHandleGestureThresholds.SCRUB_STEP_LANDSCAPE_DP, landscapeStep, 0.001f)

        val sm = CollapsedHandleGestureStateMachine(thresholds)

        // Start near far-left bottom edge with active item = 2 of 5: MUST anchor at 2.0f (never jump to 0!)
        sm.onPointerDown(180f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        val openEv = sm.onPointerMove(180f, 945f, initialIndex = 2, stepPx = portraitStep, itemCount = 5)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(CollapsedHandleGestureMode.SCRUBBING_SWITCHER, sm.mode)
        assertEquals(2.0f, openEv.continuousIndex, 0.001f)
        assertEquals(2, openEv.selectedIndex)
        assertFalse(openEv.inCancelZone)

        // Continuous half-step right (+52px) -> 2.5f, rounds to 3
        val halfRight = sm.onPointerMove(180f + portraitStep * 0.5f, 940f, initialIndex = 2, stepPx = portraitStep, itemCount = 5)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(2.5f, halfRight.continuousIndex, 0.001f)
        assertEquals(3, halfRight.selectedIndex)
        assertFalse(halfRight.inCancelZone)

        // Scrub far right beyond end -> clamps cleanly at 4.0f (index 4)
        val clampRight = sm.onPointerMove(180f + portraitStep * 5f, 935f, initialIndex = 2, stepPx = portraitStep, itemCount = 5)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(4.0f, clampRight.continuousIndex, 0.001f)
        assertEquals(4, clampRight.selectedIndex)

        // Scrub left past start -> clamps cleanly at 0.0f (index 0) and commits 0 on release
        val clampLeft = sm.onPointerMove(180f - portraitStep * 4f, 935f, initialIndex = 2, stepPx = portraitStep, itemCount = 5)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(0.0f, clampLeft.continuousIndex, 0.001f)
        assertEquals(0, clampLeft.selectedIndex)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(0),
            sm.onPointerUp(180f - portraitStep * 4f, 935f, timeMs = 1350L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // Dragging back toward bottom edge (<16dp inward) enters cancel zone and cancels cleanly on release
        sm.onPointerDown(500f, 980f, timeMs = 2000L, edge = DockHandleEdge.BOTTOM)
        sm.onPointerMove(500f, 940f, initialIndex = 2, stepPx = portraitStep, itemCount = 5)
        val cancelZone = sm.onPointerMove(500f + portraitStep, 970f, initialIndex = 2, stepPx = portraitStep, itemCount = 5)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(3.0f, cancelZone.continuousIndex, 0.001f)
        assertNull(cancelZone.selectedIndex)
        assertTrue(cancelZone.inCancelZone)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCancelled,
            sm.onPointerUp(500f + portraitStep, 970f, timeMs = 2250L, containerWidth = 1000f, containerHeight = 1000f)
        )
    }

    @Test
    fun landscapeStepAndSideDockedHorizontalScrubWorkSmoothly() {
        val sm = CollapsedHandleGestureStateMachine(thresholds)
        val landscapeStep = thresholds.scrubStepPx(isLandscape = true)

        // Top edge in landscape: swipe DOWN (>28dp inward), then glide right by 1 landscape step (128px)
        sm.onPointerDown(600f, 16f, timeMs = 1000L, edge = DockHandleEdge.TOP)
        val topOpen = sm.onPointerMove(600f, 52f, initialIndex = 1, stepPx = landscapeStep, itemCount = 4)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(1.0f, topOpen.continuousIndex, 0.001f)
        assertEquals(1, topOpen.selectedIndex)
        val topRight = sm.onPointerMove(600f + landscapeStep, 60f, initialIndex = 1, stepPx = landscapeStep, itemCount = 4)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(2.0f, topRight.continuousIndex, 0.001f)
        assertEquals(2, topRight.selectedIndex)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(2),
            sm.onPointerUp(600f + landscapeStep, 60f, timeMs = 1200L, containerWidth = 1600f, containerHeight = 800f)
        )

        // RIGHT and LEFT side edges MUST ignore horizontal inward swipes so Android 10+ edge-Back
        // gestures are never hijacked; tap-to-expand and vertical along-edge Space swipes still work.
        sm.onPointerDown(1584f, 400f, timeMs = 2000L, edge = DockHandleEdge.RIGHT)
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerMove(
                1530f,
                400f,
                initialIndex = 2,
                stepPx = landscapeStep,
                itemCount = 4,
                containerWidth = 1600f,
                containerHeight = 800f
            )
        )
        assertEquals(CollapsedHandleGestureMode.PRESSING, sm.mode)
        assertEquals(
            CollapsedHandleGestureEvent.Cancelled,
            sm.onPointerUp(1530f, 400f, timeMs = 2150L, containerWidth = 1600f, containerHeight = 800f)
        )

        sm.onPointerDown(16f, 200f, timeMs = 3000L, edge = DockHandleEdge.LEFT)
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerMove(
                70f,
                200f,
                initialIndex = 0,
                stepPx = landscapeStep,
                itemCount = 4,
                containerWidth = 1600f,
                containerHeight = 800f
            )
        )
        assertEquals(CollapsedHandleGestureMode.PRESSING, sm.mode)
        assertEquals(
            CollapsedHandleGestureEvent.Cancelled,
            sm.onPointerUp(70f, 200f, timeMs = 3150L, containerWidth = 1600f, containerHeight = 800f)
        )

        // Vertical along-edge swipe on RIGHT edge still switches Space cleanly
        sm.onPointerDown(1584f, 400f, timeMs = 3500L, edge = DockHandleEdge.RIGHT)
        assertEquals(
            CollapsedHandleGestureEvent.SwitchSpace(+1),
            sm.onPointerMove(1580f, 355f, initialIndex = 2, stepPx = landscapeStep, itemCount = 4)
        )
        sm.onPointerUp(1580f, 355f, timeMs = 3620L, containerWidth = 1600f, containerHeight = 800f)

        // Reachability guarantee on narrow 390dp Portrait phone: starting from center (195dp) with
        // initialIndex = 0 and 6 items, moving thumb to right edge margin (358dp) MUST reach index 5!
        val reachLast = computeRelativeScrubState(
            pointerAxisPx = 358f,
            anchorAxisPx = 195f,
            initialIndex = 0,
            stepPx = thresholds.scrubStepPx(isLandscape = false),
            inwardDepthPx = 48f,
            cancelThresholdPx = thresholds.inwardCancelPx,
            itemCount = 6,
            containerAxisSpanPx = 390f,
            edgeMarginPx = thresholds.scrubEdgeMarginPx,
            minStepPx = thresholds.scrubMinStepPx
        )
        assertEquals(5.0f, reachLast.continuousIndex, 0.001f)
        assertEquals(5, reachLast.selectedIndex)

        // Direct computeRelativeScrubState edge cases (empty list & cancel zone)
        val emptyState = computeRelativeScrubState(100f, 100f, 0, 52f, 40f, 16f, itemCount = 0)
        assertNull(emptyState.selectedIndex)
        assertTrue(emptyState.inCancelZone)
        val cancelState = computeRelativeScrubState(200f, 100f, 1, 100f, 10f, 16f, itemCount = 4)
        assertEquals(2.0f, cancelState.continuousIndex, 0.001f)
        assertNull(cancelState.selectedIndex)
        assertTrue(cancelState.inCancelZone)
    }

    @Test
    fun quickSwitcherDeduplicatesActiveHostDisplaysAndKeepsOtherHostsAndV05Fallback() {
        val stateV06 = SessionUiState(
            activeHostId = "mac-1",
            hostName = "MacBook Pro",
            hostOs = "macos",
            isConnected = true,
            connectedHosts = listOf(
                SessionHostSummary("mac-1", "MacBook Pro", "macos", HostSlotStatus.ACTIVE, isActive = true),
                SessionHostSummary("win-1", "Windows PC", "windows", HostSlotStatus.WARM_STANDBY, isActive = false),
                SessionHostSummary("mac-2", "Mac Studio", "macos", HostSlotStatus.SAVED, isActive = false)
            ),
            hostSupportsDisplaySwitch = true,
            activeDisplayId = "primary",
            hostDisplays = listOf(
                HostDisplayOption("virtual", "虚拟副屏", 2560, 1440, 2, isPrimary = false, isVirtual = true),
                HostDisplayOption("primary", "主屏", 3024, 1964, 2, isPrimary = true, isVirtual = false)
            )
        )
        val itemsV06 = buildQuickSwitcherItems(stateV06)
        // Active host's 2 displays + 2 OTHER hosts = 4 distinct screens (NO duplicate "mac-1" HostItem!)
        assertEquals(4, itemsV06.size)
        val d0 = itemsV06[0] as QuickSwitcherItem.DisplayItem
        val d1 = itemsV06[1] as QuickSwitcherItem.DisplayItem
        val h0 = itemsV06[2] as QuickSwitcherItem.HostItem
        val h1 = itemsV06[3] as QuickSwitcherItem.HostItem

        assertEquals("display:mac-1:virtual", d0.previewKey)
        assertFalse(d0.isActive)
        assertEquals("虚拟副屏", d0.displayKindTag)

        assertEquals("display:mac-1:primary", d1.previewKey)
        assertTrue(d1.isActive)
        assertEquals("实体主屏", d1.displayKindTag)
        assertEquals(3024, d1.width)
        assertEquals(1964, d1.height)

        assertEquals("host:win-1", h0.previewKey)
        assertEquals("host:mac-2", h1.previewKey)
        assertFalse(itemsV06.any { it is QuickSwitcherItem.HostItem && it.hostId == "mac-1" })
        assertEquals(1, activeQuickSwitcherIndex(itemsV06))

        // Legacy v0.5 host: displays not included, active host IS shown as HostItem and anchored cleanly
        val stateV05 = stateV06.copy(hostSupportsDisplaySwitch = false)
        val itemsV05 = buildQuickSwitcherItems(stateV05)
        assertEquals(3, itemsV05.size)
        assertFalse(itemsV05.any { it is QuickSwitcherItem.DisplayItem })
        assertTrue(itemsV05[0] is QuickSwitcherItem.HostItem && itemsV05[0].isActive)
        assertEquals(0, activeQuickSwitcherIndex(itemsV05))
    }

    @Test
    fun quickSwitcherExpandsWarmStandbyV06HostDisplaysWhenActiveHostIsLegacyOrV06() {
        val macDisplays = listOf(
            HostDisplayOption("virtual", "虚拟副屏", 1260, 2800, 3, isPrimary = false, isVirtual = true),
            HostDisplayOption("primary", "Built-in Display", 3024, 1964, 2, isPrimary = true, isVirtual = false),
            HostDisplayOption("physical:2", "Studio Display", 5120, 2880, 2, isPrimary = false, isVirtual = false)
        )
        val winDisplays = listOf(
            HostDisplayOption("primary", "主屏", 2560, 1440, 1, isPrimary = true, isVirtual = false),
            HostDisplayOption("virtual", "虚拟副屏", 1280, 720, 1, isPrimary = false, isVirtual = true)
        )

        // Case 1: Active host is legacy v0.5 Windows; Mac is WARM_STANDBY v0.6 with 3 displays.
        // All 3 Mac displays MUST stay directly selectable in 1 step (never collapsed to 1 HostItem!).
        val winV05ActiveState = SessionUiState(
            activeHostId = "win-1",
            hostName = "Windows PC",
            hostOs = "windows",
            isConnected = true,
            hostSupportsDisplaySwitch = false,
            hostDisplays = emptyList(),
            connectedHosts = listOf(
                SessionHostSummary(
                    hostId = "win-1",
                    hostName = "Windows PC",
                    hostOs = "windows",
                    status = HostSlotStatus.ACTIVE,
                    isActive = true,
                    supportsV06Controls = false
                ),
                SessionHostSummary(
                    hostId = "mac-1",
                    hostName = "MacBook Pro",
                    hostOs = "macos",
                    status = HostSlotStatus.WARM_STANDBY,
                    isActive = false,
                    activeDisplayId = "primary",
                    supportsV06Controls = true,
                    displays = macDisplays
                ),
                SessionHostSummary(
                    hostId = "mac-2",
                    hostName = "Mac Studio",
                    hostOs = "macos",
                    status = HostSlotStatus.SAVED,
                    isActive = false
                )
            )
        )
        val itemsWinV05 = buildQuickSwitcherItems(winV05ActiveState)
        assertEquals(5, itemsWinV05.size)
        assertTrue(itemsWinV05[0] is QuickSwitcherItem.HostItem && itemsWinV05[0].isActive)
        assertEquals("host:win-1", itemsWinV05[0].previewKey)
        assertEquals(0, activeQuickSwitcherIndex(itemsWinV05))
        assertFalse(itemsWinV05.any { it is QuickSwitcherItem.HostItem && it.hostId == "mac-1" })

        val macCards = itemsWinV05.subList(1, 4).map { it as QuickSwitcherItem.DisplayItem }
        assertEquals(listOf("virtual", "primary", "physical:2"), macCards.map { it.displayId })
        assertTrue(macCards.all { it.hostId == "mac-1" && it.showHostPrefix && !it.isActive })
        assertTrue(macCards.all { it.osShortTag == "Mac" && it.hostStatus == HostSlotStatus.WARM_STANDBY })
        assertEquals("MacBook Pro · 虚拟副屏", macCards[0].title)
        assertTrue(macCards[0].subtitle.startsWith("待机秒切"))
        assertTrue(itemsWinV05[4] is QuickSwitcherItem.HostItem && itemsWinV05[4].previewKey == "host:mac-2")

        // Case 2: Both Windows and Mac are v0.6 -> all 5 screens expanded, zero duplicate HostItems
        val dualV06State = winV05ActiveState.copy(
            hostSupportsDisplaySwitch = true,
            activeDisplayId = "primary",
            hostDisplays = winDisplays,
            connectedHosts = listOf(
                SessionHostSummary(
                    hostId = "win-1",
                    hostName = "Windows PC",
                    hostOs = "windows",
                    status = HostSlotStatus.ACTIVE,
                    isActive = true,
                    activeDisplayId = "primary",
                    supportsV06Controls = true,
                    displays = winDisplays
                ),
                SessionHostSummary(
                    hostId = "mac-1",
                    hostName = "MacBook Pro",
                    hostOs = "macos",
                    status = HostSlotStatus.WARM_STANDBY,
                    isActive = false,
                    activeDisplayId = "virtual",
                    supportsV06Controls = true,
                    displays = macDisplays
                )
            )
        )
        val itemsDual = buildQuickSwitcherItems(dualV06State)
        assertEquals(5, itemsDual.size)
        assertTrue(itemsDual.all { it is QuickSwitcherItem.DisplayItem })
        val firstWin = itemsDual[0] as QuickSwitcherItem.DisplayItem
        assertEquals("win-1", firstWin.hostId)
        assertEquals("primary", firstWin.displayId)
        assertEquals("Win", firstWin.osShortTag)
        assertTrue(firstWin.isActive)
        assertEquals(0, activeQuickSwitcherIndex(itemsDual))

        // Case 3: Disconnected host must NOT expose stale displays
        val disconnectedStandbyState = winV05ActiveState.copy(
            connectedHosts = listOf(
                winV05ActiveState.connectedHosts[0],
                winV05ActiveState.connectedHosts[1].copy(status = HostSlotStatus.DISCONNECTED)
            )
        )
        val itemsDisconnected = buildQuickSwitcherItems(disconnectedStandbyState)
        assertEquals(2, itemsDisconnected.size)
        assertTrue(itemsDisconnected[1] is QuickSwitcherItem.HostItem)
        assertEquals("host:mac-1", itemsDisconnected[1].previewKey)
    }

    @Test
    fun expandedDockSupportsSwipeUpQuickSwitcherHorizontalSpaceSwipeAndUnblockedButtonTaps() {
        val sm = ExpandedDockGestureStateMachine(thresholds)
        val portraitStep = thresholds.scrubStepPx(isLandscape = false)

        // 1. Tap with small jitter MUST stay unlatched so child dock buttons click normally
        sm.onPointerDown(195f, 780f)
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerMove(201f, 774f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
        )
        assertFalse(sm.isGestureLatched)
        assertEquals(CollapsedHandleGestureEvent.None, sm.onPointerUp())

        // 2. Horizontal swipe >= 48dp latches SPACE_SWIPED and emits SwitchSpace
        sm.onPointerDown(195f, 780f)
        val spaceEv = sm.onPointerMove(140f, 775f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
        assertEquals(CollapsedHandleGestureEvent.SwitchSpace(+1), spaceEv)
        assertTrue(sm.isGestureLatched)
        assertEquals(CollapsedHandleGestureEvent.None, sm.onPointerUp())

        // 3. Upward swipe >= 28dp latches SCRUBBING_SWITCHER anchored at active index 1, scrubs to index 3, and commits
        sm.onPointerDown(195f, 780f)
        val openEv = sm.onPointerMove(195f, 745f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertTrue(sm.isGestureLatched)
        assertEquals(1.0f, openEv.continuousIndex, 0.001f)
        assertEquals(1, openEv.selectedIndex)
        assertFalse(openEv.inCancelZone)

        val rightEv = sm.onPointerMove(195f + portraitStep * 2f, 730f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(3.0f, rightEv.continuousIndex, 0.001f)
        assertEquals(3, rightEv.selectedIndex)
        assertEquals(CollapsedHandleGestureEvent.SwitcherCommitted(3), sm.onPointerUp())

        // 4. Dragging back down into cancel zone (< 16dp above start) cancels cleanly on release
        sm.onPointerDown(195f, 780f)
        sm.onPointerMove(195f, 745f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
        val cancelEv = sm.onPointerMove(240f, 772f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertTrue(cancelEv.inCancelZone)
        assertNull(cancelEv.selectedIndex)
        assertEquals(CollapsedHandleGestureEvent.SwitcherCancelled, sm.onPointerUp())
    }

    private class InMemorySharedPreferences : SharedPreferences {
        private val data = LinkedHashMap<String, Any?>()
        override fun getAll(): MutableMap<String, *> = HashMap(data)
        override fun getString(key: String?, defValue: String?): String? = data[key] as? String ?: defValue
        @Suppress("UNCHECKED_CAST")
        override fun getStringSet(key: String?, defValues: MutableSet<String>?): MutableSet<String>? =
            data[key] as? MutableSet<String> ?: defValues
        override fun getInt(key: String?, defValue: Int): Int = data[key] as? Int ?: defValue
        override fun getLong(key: String?, defValue: Long): Long = data[key] as? Long ?: defValue
        override fun getFloat(key: String?, defValue: Float): Float = data[key] as? Float ?: defValue
        override fun getBoolean(key: String?, defValue: Boolean): Boolean = data[key] as? Boolean ?: defValue
        override fun contains(key: String?): Boolean = data.containsKey(key)
        override fun edit(): SharedPreferences.Editor = object : SharedPreferences.Editor {
            private val pending = LinkedHashMap<String, Any?>()
            private var clearAll = false
            override fun putString(key: String?, value: String?) = apply { if (key != null) pending[key] = value }
            override fun putStringSet(key: String?, values: MutableSet<String>?) = apply { if (key != null) pending[key] = values }
            override fun putInt(key: String?, value: Int) = apply { if (key != null) pending[key] = value }
            override fun putLong(key: String?, value: Long) = apply { if (key != null) pending[key] = value }
            override fun putFloat(key: String?, value: Float) = apply { if (key != null) pending[key] = value }
            override fun putBoolean(key: String?, value: Boolean) = apply { if (key != null) pending[key] = value }
            override fun remove(key: String?) = apply { if (key != null) pending[key] = REMOVED }
            override fun clear() = apply { clearAll = true }
            override fun commit(): Boolean { apply(); return true }
            override fun apply() {
                if (clearAll) data.clear()
                for ((k, v) in pending) {
                    if (v === REMOVED) data.remove(k) else data[k] = v
                }
            }
        }
        override fun registerOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) {}
        override fun unregisterOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) {}
        companion object {
            private val REMOVED = Any()
        }
    }
}
