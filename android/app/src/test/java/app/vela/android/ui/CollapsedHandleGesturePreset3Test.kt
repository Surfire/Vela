package app.vela.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class CollapsedHandleGesturePreset3Test {

    private val thresholds = CollapsedHandleGestureThresholds.forDensity(density = 1f)
    private val portraitStep = thresholds.scrubStepPx(isLandscape = false)

    @Test
    fun inwardSwipeEmitsTriggerMissionControlWhenFallbackEnabledAndItemCountAtMostOne() {
        val sm = CollapsedHandleGestureStateMachine(
            thresholds = thresholds,
            allowMissionControlFallback = true
        )

        val edgeCases = listOf(
            Triple(DockHandleEdge.BOTTOM, Pair(500f, 980f), Pair(500f, 940f)),
            Triple(DockHandleEdge.TOP, Pair(500f, 20f), Pair(500f, 60f))
        )

        for (itemCount in listOf(0, 1)) {
            for ((edge, down, move) in edgeCases) {
                sm.onPointerDown(down.first, down.second, timeMs = 1000L, edge = edge)
                val ev = sm.onPointerMove(
                    x = move.first,
                    y = move.second,
                    initialIndex = 0,
                    stepPx = portraitStep,
                    itemCount = itemCount,
                    containerWidth = 1000f,
                    containerHeight = 1000f
                )
                assertEquals(
                    "edge=$edge itemCount=$itemCount should trigger Mission Control",
                    CollapsedHandleGestureEvent.TriggerMissionControl,
                    ev
                )
                assertEquals(CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED, sm.mode)
                // Further motion must not double-fire
                assertEquals(
                    CollapsedHandleGestureEvent.None,
                    sm.onPointerMove(
                        x = move.first,
                        y = move.second,
                        initialIndex = 0,
                        stepPx = portraitStep,
                        itemCount = itemCount,
                        containerWidth = 1000f,
                        containerHeight = 1000f
                    )
                )
                assertEquals(
                    CollapsedHandleGestureEvent.None,
                    sm.onPointerUp(move.first, move.second, timeMs = 1150L, containerWidth = 1000f, containerHeight = 1000f)
                )
                assertEquals(CollapsedHandleGestureMode.IDLE, sm.mode)
            }
        }

        // Side edges (LEFT / RIGHT) MUST never trigger inward Mission Control or Quick Switcher
        // so Android 10+ horizontal edge-Back gestures are never hijacked.
        val sideEdgeCases = listOf(
            Triple(DockHandleEdge.LEFT, Pair(20f, 500f), Pair(70f, 500f)),
            Triple(DockHandleEdge.RIGHT, Pair(980f, 500f), Pair(930f, 500f))
        )
        for (itemCount in listOf(0, 1, 4)) {
            for ((edge, down, move) in sideEdgeCases) {
                sm.onPointerDown(down.first, down.second, timeMs = 1500L, edge = edge)
                val ev = sm.onPointerMove(
                    x = move.first,
                    y = move.second,
                    initialIndex = 0,
                    stepPx = portraitStep,
                    itemCount = itemCount,
                    containerWidth = 1000f,
                    containerHeight = 1000f
                )
                assertEquals(
                    "side edge=$edge itemCount=$itemCount must ignore inward swipe",
                    CollapsedHandleGestureEvent.None,
                    ev
                )
                assertEquals(CollapsedHandleGestureMode.PRESSING, sm.mode)
                sm.onPointerCancel()
            }
        }

        // Along-edge swipe STILL switches Spaces in fallback mode
        sm.onPointerDown(500f, 980f, timeMs = 2000L, edge = DockHandleEdge.BOTTOM)
        val spaceEv = sm.onPointerMove(455f, 976f, initialIndex = 0, stepPx = portraitStep, itemCount = 1)
        assertEquals(CollapsedHandleGestureEvent.SwitchSpace(+1), spaceEv)
        assertEquals(CollapsedHandleGestureMode.SPACE_SWIPED, sm.mode)
        sm.onPointerUp(455f, 976f, timeMs = 2120L, containerWidth = 1000f, containerHeight = 1000f)
    }

    @Test
    fun multiItemInwardSwipeUniquelyCommitsQuickSwitcherRegardlessOfSpeed() {
        val sm = CollapsedHandleGestureStateMachine(
            thresholds = thresholds,
            allowMissionControlFallback = true,
            quickFlickMissionControlEnabled = true
        )

        // 1. With itemCount > 1, inward swipe enters Quick Switcher and scrubs cleanly
        sm.onPointerDown(500f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        val openEv = sm.onPointerMove(500f, 945f, initialIndex = 1, stepPx = portraitStep, itemCount = 4)
        assertTrue(openEv is CollapsedHandleGestureEvent.SwitcherScrubUpdated)
        assertEquals(CollapsedHandleGestureMode.SCRUBBING_SWITCHER, sm.mode)
        val scrubEv = sm.onPointerMove(500f + portraitStep * 2f, 900f, initialIndex = 1, stepPx = portraitStep, itemCount = 4)
            as CollapsedHandleGestureEvent.SwitcherScrubUpdated
        assertEquals(3, scrubEv.selectedIndex)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(3),
            sm.onPointerUp(500f + portraitStep * 2f, 900f, timeMs = 1150L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // 2. Fast deep straight inward flick (<220ms) MUST NOT speed-fork into Mission Control:
        //    inward swipe uniquely commits Quick Switcher deterministically!
        sm.onPointerDown(500f, 980f, timeMs = 2000L, edge = DockHandleEdge.BOTTOM)
        sm.onPointerMove(500f, 945f, initialIndex = 1, stepPx = portraitStep, itemCount = 4)
        sm.onPointerMove(504f, 895f, initialIndex = 1, stepPx = portraitStep, itemCount = 4) // 85dp inward in 140ms
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(1),
            sm.onPointerUp(504f, 895f, timeMs = 2140L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // 3. Slow straight inward hold (>220ms) also commits Quick Switcher identically
        sm.onPointerDown(500f, 980f, timeMs = 3000L, edge = DockHandleEdge.BOTTOM)
        sm.onPointerMove(500f, 895f, initialIndex = 1, stepPx = portraitStep, itemCount = 4)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(1),
            sm.onPointerUp(500f, 895f, timeMs = 3360L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // 4. Fast deep inward flick that slides back to cancel zone (<16dp) cancels cleanly
        sm.onPointerDown(500f, 980f, timeMs = 4000L, edge = DockHandleEdge.BOTTOM)
        sm.onPointerMove(500f, 895f, initialIndex = 1, stepPx = portraitStep, itemCount = 4)
        sm.onPointerMove(500f, 972f, initialIndex = 1, stepPx = portraitStep, itemCount = 4)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCancelled,
            sm.onPointerUp(500f, 972f, timeMs = 4150L, containerWidth = 1000f, containerHeight = 1000f)
        )
    }

    @Test
    fun dedicatedMissionControlQuickSwipeModeAlwaysTriggersDirectlyAndKeepsOtherGestures() {
        val sm = CollapsedHandleGestureStateMachine(
            thresholds = thresholds,
            inwardActionMode = CollapsedHandleInwardActionMode.MISSION_CONTROL_QUICK_SWIPE
        )

        // Even with 5 switcher items, inward swipe immediately emits TriggerMissionControl
        sm.onPointerDown(500f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        assertEquals(
            CollapsedHandleGestureEvent.TriggerMissionControl,
            sm.onPointerMove(500f, 945f, initialIndex = 2, stepPx = portraitStep, itemCount = 5)
        )
        assertEquals(CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED, sm.mode)
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerUp(500f, 945f, timeMs = 1120L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // Along-edge swipe still emits SwitchSpace
        sm.onPointerDown(500f, 980f, timeMs = 2000L, edge = DockHandleEdge.BOTTOM)
        assertEquals(
            CollapsedHandleGestureEvent.SwitchSpace(-1),
            sm.onPointerMove(550f, 978f, initialIndex = 2, stepPx = portraitStep, itemCount = 5)
        )
        sm.onPointerUp(550f, 978f, timeMs = 2120L, containerWidth = 1000f, containerHeight = 1000f)

        // Quick tap still expands dock
        sm.onPointerDown(500f, 980f, timeMs = 3000L, edge = DockHandleEdge.BOTTOM)
        assertEquals(
            CollapsedHandleGestureEvent.TapExpandDock,
            sm.onPointerUp(502f, 979f, timeMs = 3120L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // Long press still enters reposition drag
        sm.onPointerDown(500f, 980f, timeMs = 4000L, edge = DockHandleEdge.BOTTOM)
        assertEquals(CollapsedHandleGestureEvent.EnteredRepositionDrag, sm.onLongPressTimeout(4460L))
        sm.onPointerCancel()
    }

    @Test
    fun defaultConfigPreservesLegacyBehaviorWithoutMissionControlFallback() {
        val sm = CollapsedHandleGestureStateMachine(thresholds)

        // itemCount == 0 -> inward swipe does not trigger Mission Control
        sm.onPointerDown(500f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerMove(500f, 930f, initialIndex = 0, stepPx = portraitStep, itemCount = 0)
        )
        assertEquals(CollapsedHandleGestureMode.PRESSING, sm.mode)
        sm.onPointerCancel()

        // itemCount == 1 -> inward swipe enters SCRUBBING_SWITCHER as before
        sm.onPointerDown(500f, 980f, timeMs = 2000L, edge = DockHandleEdge.BOTTOM)
        val ev = sm.onPointerMove(500f, 930f, initialIndex = 0, stepPx = portraitStep, itemCount = 1)
        assertTrue(ev is CollapsedHandleGestureEvent.SwitcherScrubUpdated)
        assertEquals(CollapsedHandleGestureMode.SCRUBBING_SWITCHER, sm.mode)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(0),
            sm.onPointerUp(500f, 930f, timeMs = 2120L, containerWidth = 1000f, containerHeight = 1000f)
        )
    }

    @Test
    fun expandedDockSupportsPreset3MissionControlFallbackQuickFlickAndPointerLatching() {
        val sm = ExpandedDockGestureStateMachine(
            thresholds = thresholds,
            allowMissionControlFallback = true,
            quickFlickMissionControlEnabled = true
        )

        // 1. Single-target upward swipe triggers Mission Control and latches gesture so buttons don't click
        sm.onPointerDown(200f, 800f, timeMs = 1000L)
        assertEquals(
            CollapsedHandleGestureEvent.TriggerMissionControl,
            sm.onPointerMove(200f, 760f, initialIndex = 0, stepPx = portraitStep, itemCount = 1, containerWidth = 390f)
        )
        assertTrue(sm.isGestureLatched)
        assertEquals(CollapsedHandleGestureMode.MISSION_CONTROL_TRIGGERED, sm.mode)
        assertEquals(CollapsedHandleGestureEvent.None, sm.onPointerUp(timeMs = 1120L))
        assertFalse(sm.isGestureLatched)

        // 2. Multi-target fast deep upward flick (<220ms) does NOT speed-fork into Mission Control
        sm.onPointerDown(200f, 800f, timeMs = 2000L)
        val openEv = sm.onPointerMove(200f, 765f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
        assertTrue(openEv is CollapsedHandleGestureEvent.SwitcherScrubUpdated)
        sm.onPointerMove(205f, 718f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
        assertEquals(CollapsedHandleGestureEvent.SwitcherCommitted(1), sm.onPointerUp(timeMs = 2150L))

        // 3. Multi-target upward swipe + horizontal scrub still switches cards cleanly
        sm.onPointerDown(200f, 800f, timeMs = 3000L)
        sm.onPointerMove(200f, 765f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
        sm.onPointerMove(200f + portraitStep, 720f, initialIndex = 1, stepPx = portraitStep, itemCount = 4, containerWidth = 390f)
        assertEquals(CollapsedHandleGestureEvent.SwitcherCommitted(2), sm.onPointerUp(timeMs = 3150L))

        // 4. Small jitter tap stays unlatched so child click / long-press never breaks
        sm.onPointerDown(200f, 800f, timeMs = 4000L)
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerMove(204f, 796f, initialIndex = 1, stepPx = portraitStep, itemCount = 1, containerWidth = 390f)
        )
        assertFalse(sm.isGestureLatched)
        assertEquals(CollapsedHandleGestureEvent.None, sm.onPointerUp(timeMs = 4520L))
    }
}
