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
    fun quickTapExpandsDockWhileSlowOrMovedPressDoesNot() {
        val sm = CollapsedHandleGestureStateMachine(thresholds)

        // Short clean tap (<12dp, <400ms) -> TapExpandDock
        sm.onPointerDown(500f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        val tapRes = sm.onPointerUp(504f, 978f, timeMs = 1180L, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(CollapsedHandleGestureEvent.TapExpandDock, tapRes)
        assertEquals(CollapsedHandleGestureMode.IDLE, sm.mode)

        // Held >= 400ms without entering long-press -> Cancelled (not tap)
        sm.onPointerDown(500f, 980f, timeMs = 2000L, edge = DockHandleEdge.BOTTOM)
        val slowRes = sm.onPointerUp(501f, 980f, timeMs = 2410L, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(CollapsedHandleGestureEvent.Cancelled, slowRes)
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
        val moveEv = sm.onPointerMove(12f, 50f, barStartPx = 0f, barSpanPx = 300f, itemCount = 3)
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
        val leftSwipe = sm.onPointerMove(460f, 976f, barStartPx = 200f, barSpanPx = 600f, itemCount = 3)
        assertEquals(CollapsedHandleGestureEvent.SwitchSpace(+1), leftSwipe)
        // Further movement during same gesture does not double-fire
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerMove(400f, 975f, barStartPx = 200f, barSpanPx = 600f, itemCount = 3)
        )
        assertEquals(
            CollapsedHandleGestureEvent.None,
            sm.onPointerUp(400f, 975f, timeMs = 1150L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // Left edge: swipe down (>36dp) -> -1
        sm.onPointerDown(16f, 500f, timeMs = 2000L, edge = DockHandleEdge.LEFT)
        val downSwipe = sm.onPointerMove(22f, 545f, barStartPx = 200f, barSpanPx = 400f, itemCount = 3)
        assertEquals(CollapsedHandleGestureEvent.SwitchSpace(-1), downSwipe)
        sm.onPointerUp(22f, 545f, timeMs = 2120L, containerWidth = 1000f, containerHeight = 1000f)
    }

    @Test
    fun inwardScrubSelectsAndCommitsOrCancelsCleanlyOnReturnToEdge() {
        val sm = CollapsedHandleGestureStateMachine(thresholds)

        // Bottom edge: swipe UP (>28dp) -> enters SCRUBBING_SWITCHER
        sm.onPointerDown(500f, 980f, timeMs = 1000L, edge = DockHandleEdge.BOTTOM)
        val openEv = sm.onPointerMove(500f, 945f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(CollapsedHandleGestureMode.SCRUBBING_SWITCHER, sm.mode)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = 1, inCancelZone = false),
            openEv
        )

        // Scrub left to index 0, then right to index 2, then release -> commits index 2
        val scrubLeft = sm.onPointerMove(370f, 930f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = 0, inCancelZone = false),
            scrubLeft
        )
        val scrubRight = sm.onPointerMove(620f, 930f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = 2, inCancelZone = false),
            scrubRight
        )
        val committed = sm.onPointerUp(620f, 930f, timeMs = 1400L, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(CollapsedHandleGestureEvent.SwitcherCommitted(2), committed)

        // Dragging back toward bottom edge (<16dp inward) enters cancel zone and cancels cleanly on release
        sm.onPointerDown(500f, 980f, timeMs = 2000L, edge = DockHandleEdge.BOTTOM)
        sm.onPointerMove(500f, 940f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        val cancelZone = sm.onPointerMove(500f, 970f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = null, inCancelZone = true),
            cancelZone
        )
        val cancelled = sm.onPointerUp(500f, 970f, timeMs = 2250L, containerWidth = 1000f, containerHeight = 1000f)
        assertEquals(CollapsedHandleGestureEvent.SwitcherCancelled, cancelled)

        // Right edge: swipe LEFT (>28dp inward) opens vertical Quick Switcher, then scrub Y to index 0
        sm.onPointerDown(984f, 500f, timeMs = 3000L, edge = DockHandleEdge.RIGHT)
        val rightOpen = sm.onPointerMove(950f, 500f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(CollapsedHandleGestureMode.SCRUBBING_SWITCHER, sm.mode)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = 1, inCancelZone = false),
            rightOpen
        )
        val rightScrubUp = sm.onPointerMove(950f, 410f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = 0, inCancelZone = false),
            rightScrubUp
        )
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(0),
            sm.onPointerUp(950f, 410f, timeMs = 3200L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // Top edge: swipe DOWN (>28dp inward) opens horizontal Quick Switcher
        sm.onPointerDown(500f, 16f, timeMs = 4000L, edge = DockHandleEdge.TOP)
        val topOpen = sm.onPointerMove(500f, 50f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(CollapsedHandleGestureMode.SCRUBBING_SWITCHER, sm.mode)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = 1, inCancelZone = false),
            topOpen
        )
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(1),
            sm.onPointerUp(500f, 50f, timeMs = 4150L, containerWidth = 1000f, containerHeight = 1000f)
        )

        // Left edge: swipe RIGHT (>28dp inward) opens vertical Quick Switcher
        sm.onPointerDown(16f, 500f, timeMs = 5000L, edge = DockHandleEdge.LEFT)
        val leftOpen = sm.onPointerMove(52f, 500f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(CollapsedHandleGestureMode.SCRUBBING_SWITCHER, sm.mode)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = 1, inCancelZone = false),
            leftOpen
        )
        val leftScrubDown = sm.onPointerMove(52f, 620f, barStartPx = 350f, barSpanPx = 300f, itemCount = 3)
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherScrubUpdated(selectedIndex = 2, inCancelZone = false),
            leftScrubDown
        )
        assertEquals(
            CollapsedHandleGestureEvent.SwitcherCommitted(2),
            sm.onPointerUp(52f, 620f, timeMs = 5200L, containerWidth = 1000f, containerHeight = 1000f)
        )
    }

    @Test
    fun quickSwitcherGroupsHostsAndDisplaysAndHidesDisplaysForV05Hosts() {
        val stateV06 = SessionUiState(
            activeHostId = "mac-1",
            hostName = "MacBook Pro",
            hostOs = "macos",
            isConnected = true,
            connectedHosts = listOf(
                SessionHostSummary("mac-1", "MacBook Pro", "macos", HostSlotStatus.ACTIVE, isActive = true),
                SessionHostSummary("win-1", "Windows PC", "windows", HostSlotStatus.WARM_STANDBY, isActive = false)
            ),
            hostSupportsDisplaySwitch = true,
            activeDisplayId = "virtual",
            hostDisplays = listOf(
                HostDisplayOption("virtual", "虚拟副屏", 2560, 1440, 2, isPrimary = false, isVirtual = true),
                HostDisplayOption("primary", "主屏", 3024, 1964, 2, isPrimary = true, isVirtual = false)
            )
        )
        val itemsV06 = buildQuickSwitcherItems(stateV06)
        assertEquals(4, itemsV06.size)
        assertTrue(itemsV06[0] is QuickSwitcherItem.HostItem)
        assertTrue(itemsV06[1] is QuickSwitcherItem.HostItem)
        assertTrue(itemsV06[2] is QuickSwitcherItem.DisplayItem)
        assertTrue(itemsV06[3] is QuickSwitcherItem.DisplayItem)

        // Legacy v0.5 host: displays not included
        val stateV05 = stateV06.copy(hostSupportsDisplaySwitch = false)
        val itemsV05 = buildQuickSwitcherItems(stateV05)
        assertEquals(2, itemsV05.size)
        assertFalse(itemsV05.any { it is QuickSwitcherItem.DisplayItem })

        // resolveScrubIndex returns null in cancel zone or empty list
        assertNull(resolveScrubIndex(100f, 0f, 300f, inwardDepthPx = 10f, cancelThresholdPx = 16f, itemCount = 3))
        assertNull(resolveScrubIndex(100f, 0f, 300f, inwardDepthPx = 40f, cancelThresholdPx = 16f, itemCount = 0))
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
