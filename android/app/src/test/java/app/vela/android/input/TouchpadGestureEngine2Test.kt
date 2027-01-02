package app.vela.android.input

import android.view.MotionEvent
import app.vela.android.video.VideoViewportRect
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs

class TouchpadGestureEngine2Test {

    private data class RecordedButton(
        val button: String,
        val down: Boolean,
        val useCurrentPos: Boolean
    )

    private data class RecordedScroll(
        val dx: Float,
        val dy: Float,
        val phase: String
    )

    private data class RecordedAnchor(
        val active: Boolean,
        val x: Float,
        val y: Float
    )

    /**
     * Deterministic virtual-time scheduler for testing delayed runnables (220ms modifier arm,
     * 250ms Drag Lock, 350ms hold-drag) and 120Hz Choreographer momentum frames on pure JVM.
     */
    private class FakeGestureScheduler : TouchpadGestureScheduler {
        private data class ScheduledTask(val runnable: Runnable, val runAtMs: Long)

        var nowMs: Long = 0L
            private set

        private val tasks = mutableListOf<ScheduledTask>()
        var activeMomentumCallback: ((Long) -> Unit)? = null
            private set
        var momentumFramesPosted: Int = 0
            private set

        fun setTime(timeMs: Long) {
            nowMs = timeMs
        }

        fun advanceTo(targetTimeMs: Long) {
            while (true) {
                val next = tasks
                    .filter { it.runAtMs <= targetTimeMs }
                    .minByOrNull { it.runAtMs } ?: break
                tasks.remove(next)
                nowMs = next.runAtMs
                next.runnable.run()
            }
            nowMs = targetTimeMs
        }

        fun advanceBy(deltaMs: Long) {
            advanceTo(nowMs + deltaMs)
        }

        fun tickMomentumFrame(frameTimeNanos: Long) {
            val cb = activeMomentumCallback ?: return
            activeMomentumCallback = null
            cb(frameTimeNanos)
        }

        override fun postDelayed(runnable: Runnable, delayMs: Long) {
            tasks.removeAll { it.runnable === runnable }
            tasks.add(ScheduledTask(runnable, nowMs + delayMs))
        }

        override fun removeCallbacks(runnable: Runnable) {
            tasks.removeAll { it.runnable === runnable }
        }

        override fun postMomentumFrame(callback: (frameTimeNanos: Long) -> Unit) {
            momentumFramesPosted += 1
            activeMomentumCallback = callback
        }

        override fun removeMomentumFrame() {
            activeMomentumCallback = null
        }
    }

    private class Harness(
        var directMode: Boolean = false,
        density: Float = 2f,
        config: TouchpadTuningConfig = TouchpadTuningConfig.DEFAULT
    ) {
        val scheduler = FakeGestureScheduler()
        val viewport = VideoViewportRect(0, 0, 1000, 1000)

        val moveDeltas = mutableListOf<Pair<Float, Float>>()
        val moveAbsolutes = mutableListOf<Pair<Float, Float>>()
        val buttons = mutableListOf<RecordedButton>()
        val scrolls = mutableListOf<RecordedScroll>()
        val pinchDeltas = mutableListOf<Float>()
        val actions = mutableListOf<RemoteDesktopGestureAction>()
        val haptics = mutableListOf<TouchpadHapticKind>()
        val anchors = mutableListOf<RecordedAnchor>()
        var romConflicts: Int = 0

        val engine = TouchpadGestureEngine(
            isDirectMode = { directMode },
            getViewportRect = { viewport },
            onMoveDelta = { dx, dy -> moveDeltas.add(dx to dy) },
            onMoveAbsolute = { x, y -> moveAbsolutes.add(x to y) },
            onButton = { _, _, button, down, useCur ->
                buttons.add(RecordedButton(button, down, useCur))
            },
            onScroll = { _, _, dx, dy, phase ->
                scrolls.add(RecordedScroll(dx, dy, phase))
            },
            density = density,
            onPinchZoom = { delta, _, _ -> pinchDeltas.add(delta) },
            onGestureAction = { actions.add(it) },
            onHapticEvent = { haptics.add(it) },
            onModifierAnchorChanged = { active, x, y -> anchors.add(RecordedAnchor(active, x, y)) },
            onThreeFingerRomConflict = { romConflicts += 1 },
            config = config,
            scheduler = scheduler
        )

        fun send(
            actionMasked: Int,
            timeMs: Long,
            vararg pointers: Triple<Int, Float, Float>,
            actionIndex: Int = 0,
            canceled: Boolean = actionMasked == MotionEvent.ACTION_CANCEL
        ) {
            scheduler.advanceTo(timeMs)
            val ids = IntArray(pointers.size) { pointers[it].first }
            val xs = FloatArray(pointers.size) { pointers[it].second }
            val ys = FloatArray(pointers.size) { pointers[it].third }
            engine.processFingerTouchForTest(
                actionMasked = actionMasked,
                actionIndex = actionIndex,
                xs = xs,
                ys = ys,
                ids = ids,
                eventTimeMs = timeMs,
                canceled = canceled
            )
        }

        fun down1(timeMs: Long, x: Float, y: Float, id: Int = 0) =
            send(MotionEvent.ACTION_DOWN, timeMs, Triple(id, x, y))

        fun move1(timeMs: Long, x: Float, y: Float, id: Int = 0) =
            send(MotionEvent.ACTION_MOVE, timeMs, Triple(id, x, y))

        fun up1(timeMs: Long, x: Float, y: Float, id: Int = 0) =
            send(MotionEvent.ACTION_UP, timeMs, Triple(id, x, y))

        fun cancel1(timeMs: Long, x: Float, y: Float, id: Int = 0) =
            send(MotionEvent.ACTION_CANCEL, timeMs, Triple(id, x, y), canceled = true)

        fun clearRecorded() {
            moveDeltas.clear()
            moveAbsolutes.clear()
            buttons.clear()
            scrolls.clear()
            pinchDeltas.clear()
            actions.clear()
            haptics.clear()
            anchors.clear()
        }
    }

    // =========================================================================
    // 1. Config sanitization & RemoteGestureActionMapper
    // =========================================================================

    @Test
    fun configEnumsAndSanitizationClampInvalidSpeeds() {
        assertEquals("mac_native", GesturePreset.MAC_NATIVE.prefKey)
        assertEquals("chorded_modifier", GesturePreset.CHORDED_MODIFIER.prefKey)
        assertEquals("one_handed_capsule", GesturePreset.ONE_HANDED_CAPSULE.prefKey)
        assertEquals(GesturePreset.CHORDED_MODIFIER, GesturePreset.fromPrefKey("chorded_modifier"))
        assertEquals(GesturePreset.ONE_HANDED_CAPSULE, GesturePreset.fromPrefKey("unknown"))
        assertEquals(GesturePreset.ONE_HANDED_CAPSULE, TouchpadTuningConfig.DEFAULT.preset)

        // Form-factor safe defaults: phones (<600dp) -> ONE_HANDED_CAPSULE, tablets (>=600dp) -> CHORDED_MODIFIER
        assertEquals(GesturePreset.ONE_HANDED_CAPSULE, GesturePreset.defaultForSmallestWidthDp(360))
        assertEquals(GesturePreset.ONE_HANDED_CAPSULE, GesturePreset.defaultForSmallestWidthDp(412))
        assertEquals(GesturePreset.ONE_HANDED_CAPSULE, GesturePreset.defaultForSmallestWidthDp(599))
        assertEquals(GesturePreset.CHORDED_MODIFIER, GesturePreset.defaultForSmallestWidthDp(600))
        assertEquals(GesturePreset.CHORDED_MODIFIER, GesturePreset.defaultForSmallestWidthDp(840))
        assertEquals(GesturePreset.ONE_HANDED_CAPSULE, TouchpadTuningConfig.defaultForSmallestWidthDp(390).preset)
        assertEquals(GesturePreset.CHORDED_MODIFIER, TouchpadTuningConfig.defaultForSmallestWidthDp(720).preset)

        assertEquals("workspace", ThreeFingerRole.WORKSPACE_GESTURES.prefKey)
        assertEquals("drag", ThreeFingerRole.THREE_FINGER_DRAG.prefKey)
        assertEquals(ThreeFingerRole.THREE_FINGER_DRAG, ThreeFingerRole.fromPrefKey("drag"))
        assertEquals(ThreeFingerRole.WORKSPACE_GESTURES, ThreeFingerRole.fromPrefKey(null))

        assertEquals("workspace", ChordedSecondaryRole.WORKSPACE_GESTURES.prefKey)
        assertEquals("drag", ChordedSecondaryRole.PRECISION_DRAG.prefKey)
        assertEquals(ChordedSecondaryRole.PRECISION_DRAG, ChordedSecondaryRole.fromPrefKey("drag"))

        val lowHigh = TouchpadTuningConfig(pointerSpeed = 0.1f, scrollSpeed = 5.0f).sanitized()
        assertEquals(0.5f, lowHigh.pointerSpeed, 0.0001f)
        assertEquals(2.0f, lowHigh.scrollSpeed, 0.0001f)

        val nonFinite = TouchpadTuningConfig(
            pointerSpeed = Float.NaN,
            scrollSpeed = Float.POSITIVE_INFINITY
        ).sanitized()
        assertEquals(1.0f, nonFinite.pointerSpeed, 0.0001f)
        assertEquals(1.0f, nonFinite.scrollSpeed, 0.0001f)

        val negInf = TouchpadTuningConfig(pointerSpeed = Float.NEGATIVE_INFINITY, scrollSpeed = 1.35f).sanitized()
        assertEquals(1.0f, negInf.pointerSpeed, 0.0001f)
        assertEquals(1.35f, negInf.scrollSpeed, 0.0001f)
    }

    @Test
    fun remoteGestureActionMapperProducesExactMacOsAndWindowsWireSteps() {
        assertEquals(
            MappedRemoteAction.SwitchSpace(-1),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.SWITCH_SPACE_PREV, "macos")
        )
        assertEquals(
            MappedRemoteAction.SwitchSpace(+1),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.SWITCH_SPACE_NEXT, "windows")
        )
        assertEquals(
            MappedRemoteAction.MiddleClick,
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.MIDDLE_CLICK, "macos")
        )
        assertEquals(
            MappedRemoteAction.MiddleClick,
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.MIDDLE_CLICK, "windows")
        )

        // Mission Control / Task View
        assertEquals(
            MappedRemoteAction.KeySequence(
                listOf(
                    KeyStep(126, MacModifiers.CONTROL, true),
                    KeyStep(126, MacModifiers.CONTROL, false)
                )
            ),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.MISSION_CONTROL, "macos")
        )
        assertEquals(
            MappedRemoteAction.KeySequence(
                listOf(
                    KeyStep(55, 0, true),
                    KeyStep(48, 0, true),
                    KeyStep(48, 0, false),
                    KeyStep(55, 0, false)
                )
            ),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.MISSION_CONTROL, "Windows")
        )

        // Show Desktop / Expose
        assertEquals(
            MappedRemoteAction.KeySequence(
                listOf(
                    KeyStep(125, MacModifiers.CONTROL, true),
                    KeyStep(125, MacModifiers.CONTROL, false)
                )
            ),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.SHOW_DESKTOP_OR_EXPOSE, "macos")
        )
        assertEquals(
            MappedRemoteAction.KeySequence(
                listOf(
                    KeyStep(55, 0, true),
                    KeyStep(2, 0, true),
                    KeyStep(2, 0, false),
                    KeyStep(55, 0, false)
                )
            ),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.SHOW_DESKTOP_OR_EXPOSE, "windows")
        )

        // Navigate Back
        assertEquals(
            MappedRemoteAction.KeySequence(
                listOf(
                    KeyStep(33, MacModifiers.COMMAND, true),
                    KeyStep(33, MacModifiers.COMMAND, false)
                )
            ),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.NAVIGATE_BACK, "macos")
        )
        assertEquals(
            MappedRemoteAction.KeySequence(
                listOf(
                    KeyStep(123, MacModifiers.OPTION, true),
                    KeyStep(123, MacModifiers.OPTION, false)
                )
            ),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.NAVIGATE_BACK, "windows")
        )

        // Navigate Forward
        assertEquals(
            MappedRemoteAction.KeySequence(
                listOf(
                    KeyStep(30, MacModifiers.COMMAND, true),
                    KeyStep(30, MacModifiers.COMMAND, false)
                )
            ),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.NAVIGATE_FORWARD, "macos")
        )
        assertEquals(
            MappedRemoteAction.KeySequence(
                listOf(
                    KeyStep(124, MacModifiers.OPTION, true),
                    KeyStep(124, MacModifiers.OPTION, false)
                )
            ),
            RemoteGestureActionMapper.map(RemoteDesktopGestureAction.NAVIGATE_FORWARD, "windows")
        )

        // Confirm exact MacModifiers wire bits (NOT raw CGEventFlags!)
        assertEquals(0x02, MacModifiers.CONTROL)
        assertEquals(0x04, MacModifiers.OPTION)
        assertEquals(0x08, MacModifiers.COMMAND)
    }

    // =========================================================================
    // 2. Pointer & Scroll Tuning + Scroll Inertia Toggle
    // =========================================================================

    @Test
    fun pointerSpeedScrollSpeedNaturalScrollAndInertiaToggleAreHonored() {
        val (baseDx, _) = TouchpadPhysics.computePointerDelta(20f, 0f, 16L, 2f, pointerSpeed = 1.0f)
        val (fastDx, _) = TouchpadPhysics.computePointerDelta(20f, 0f, 16L, 2f, pointerSpeed = 2.0f)
        val (slowDx, _) = TouchpadPhysics.computePointerDelta(20f, 0f, 16L, 2f, pointerSpeed = 0.5f)
        assertEquals(baseDx * 2f, fastDx, 0.01f)
        assertEquals(baseDx * 0.5f, slowDx, 0.01f)

        // Scroll speed + naturalScroll inversion + inertia disabled still emits Ended
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                scrollSpeed = 1.5f,
                naturalScroll = false,
                scrollInertiaEnabled = false
            )
        )
        h.down1(0L, 400f, 400f)
        h.send(
            MotionEvent.ACTION_POINTER_DOWN,
            10L,
            Triple(0, 400f, 400f),
            Triple(1, 500f, 400f),
            actionIndex = 1
        )
        h.send(
            MotionEvent.ACTION_MOVE,
            26L,
            Triple(0, 400f, 460f),
            Triple(1, 500f, 460f)
        )
        assertEquals(1, h.scrolls.size)
        assertEquals("Began", h.scrolls[0].phase)
        // Dragging fingers down (+60px) with naturalScroll=false produces negative dy!
        assertTrue("Expected inverted negative dy, got ${h.scrolls[0].dy}", h.scrolls[0].dy < -100f)

        h.send(
            MotionEvent.ACTION_POINTER_UP,
            40L,
            Triple(0, 400f, 460f),
            Triple(1, 500f, 460f),
            actionIndex = 1
        )
        h.up1(50L, 400f, 460f)

        assertEquals(0, h.scheduler.momentumFramesPosted)
        assertEquals(listOf("Began", "Ended"), h.scrolls.map { it.phase })

        // Re-enable naturalScroll + inertia via updateConfig hot-swap
        h.clearRecorded()
        h.engine.updateConfig(
            TouchpadTuningConfig(
                scrollSpeed = 1.5f,
                naturalScroll = true,
                scrollInertiaEnabled = true
            )
        )
        h.down1(100L, 400f, 400f)
        h.send(
            MotionEvent.ACTION_POINTER_DOWN,
            110L,
            Triple(0, 400f, 400f),
            Triple(1, 500f, 400f),
            actionIndex = 1
        )
        h.send(
            MotionEvent.ACTION_MOVE,
            126L,
            Triple(0, 400f, 460f),
            Triple(1, 500f, 460f)
        )
        assertTrue("Expected positive natural dy, got ${h.scrolls[0].dy}", h.scrolls[0].dy > 100f)
        h.send(
            MotionEvent.ACTION_POINTER_UP,
            140L,
            Triple(0, 400f, 460f),
            Triple(1, 500f, 460f),
            actionIndex = 1
        )
        assertNotNull("Expected momentum frame scheduled", h.scheduler.activeMomentumCallback)

        // Hot-swapping scrollInertiaEnabled=false mid-momentum stops momentum and emits Ended
        h.engine.updateConfig(TouchpadTuningConfig(scrollInertiaEnabled = false))
        assertNull(h.scheduler.activeMomentumCallback)
        assertEquals("Ended", h.scrolls.last().phase)
    }

    // =========================================================================
    // 3. 250ms Drag Lock Continuation & Zero Stuck Drags
    // =========================================================================

    @Test
    fun tapToDragSupports250msDragLockContinuationAndReleasesOnTimeout() {
        val h = Harness(density = 2f, config = TouchpadTuningConfig(dragLockEnabled = true))

        // First tap
        h.down1(0L, 300f, 300f)
        h.up1(60L, 300f, 300f)
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )
        h.clearRecorded()

        // Second tap-and-drag within 280ms
        h.down1(180L, 305f, 305f)
        h.move1(210L, 360f, 305f) // beyond 6dp=12px slop -> Left Down + MoveDelta
        assertEquals(listOf(RecordedButton("Left", true, true)), h.buttons)
        assertTrue(h.moveDeltas.isNotEmpty())

        // Lift at screen edge -> Drag Lock holds Left Down for 250ms
        h.up1(260L, 420f, 305f)
        assertEquals(1, h.buttons.size) // Still only Left Down, NOT released yet!

        // Touch down again at 140ms later (< 250ms) and continue dragging -> NO Left Up, NO duplicate Left Down!
        h.down1(400L, 200f, 305f)
        h.move1(420L, 260f, 305f)
        assertEquals(1, h.buttons.size)
        assertTrue(h.moveDeltas.size >= 2)

        // Lift again -> another 250ms Drag Lock window
        h.up1(450L, 260f, 305f)
        assertEquals(1, h.buttons.size)

        // 249ms -> still held; 250ms -> cleanly released!
        h.scheduler.advanceTo(699L)
        assertEquals(1, h.buttons.size)
        h.scheduler.advanceTo(700L)
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )
    }

    @Test
    fun dragLockReleasesImmediatelyOnTapCancelOrCancelActiveGesturesOrDirectMode() {
        val h = Harness(density = 2f, config = TouchpadTuningConfig(dragLockEnabled = true))

        // Hold-drag (350ms) -> lift -> tap without moving within 250ms -> releases cleanly with NO extra click
        h.down1(0L, 300f, 300f)
        h.scheduler.advanceTo(350L)
        assertEquals(listOf(RecordedButton("Left", true, true)), h.buttons)
        h.up1(400L, 300f, 300f)
        assertEquals(1, h.buttons.size) // Drag Lock pending

        h.down1(500L, 300f, 300f)
        h.up1(540L, 302f, 302f) // Tap without moving cancels Drag Lock!
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )
        // Advancing past 250ms must NOT emit a duplicate Left Up
        h.scheduler.advanceBy(400L)
        assertEquals(2, h.buttons.size)

        // cancelActiveGestures() during pending Drag Lock releases cleanly
        h.clearRecorded()
        h.down1(1000L, 300f, 300f)
        h.scheduler.advanceTo(1350L)
        h.up1(1380L, 300f, 300f)
        assertEquals(1, h.buttons.size)
        h.engine.cancelActiveGestures()
        assertEquals(2, h.buttons.size)
        assertFalse(h.buttons.last().down)
        h.scheduler.advanceBy(400L)
        assertEquals(2, h.buttons.size)

        // Direct Mode NEVER enters Drag Lock
        h.clearRecorded()
        h.directMode = true
        h.down1(2000L, 300f, 300f)
        h.move1(2020L, 360f, 300f)
        h.up1(2050L, 360f, 300f)
        assertEquals(
            listOf(
                RecordedButton("Left", true, false),
                RecordedButton("Left", false, false)
            ),
            h.buttons
        )
    }

    // =========================================================================
    // 4. 2-Finger Horizontal Back / Forward
    // =========================================================================

    @Test
    fun twoFingerFastHorizontalFlickTriggersBackAndForwardWithoutUnendedScrollPhase() {
        val h = Harness(density = 2f, config = TouchpadTuningConfig(twoFingerBackForwardEnabled = true))

        // Crisp fast flick RIGHT (+160px = +80dp in 120ms -> 667 dp/s) -> NAVIGATE_BACK
        h.down1(0L, 300f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 10L, Triple(0, 300f, 500f), Triple(1, 380f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 60L, Triple(0, 360f, 502f), Triple(1, 440f, 502f))
        h.send(MotionEvent.ACTION_MOVE, 130L, Triple(0, 460f, 506f), Triple(1, 540f, 506f))
        h.send(MotionEvent.ACTION_POINTER_UP, 150L, Triple(0, 460f, 506f), Triple(1, 540f, 506f), actionIndex = 1)
        h.up1(160L, 460f, 506f)

        assertEquals(listOf(RemoteDesktopGestureAction.NAVIGATE_BACK), h.actions)
        assertTrue(TouchpadHapticKind.BACK_FORWARD_DETENT in h.haptics)
        // If scroll started before threshold, it MUST be terminated cleanly with "Ended"
        if (h.scrolls.isNotEmpty()) {
            assertEquals("Began", h.scrolls.first().phase)
            assertEquals("Ended", h.scrolls.last().phase)
        }
        assertEquals(0, h.scheduler.momentumFramesPosted)

        // Crisp fast flick LEFT (-160px = -80dp in 110ms) -> NAVIGATE_FORWARD
        h.clearRecorded()
        h.down1(300L, 600f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 310L, Triple(0, 600f, 500f), Triple(1, 680f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 420L, Triple(0, 440f, 504f), Triple(1, 520f, 504f))
        h.send(MotionEvent.ACTION_POINTER_UP, 440L, Triple(0, 440f, 504f), Triple(1, 520f, 504f), actionIndex = 1)
        h.up1(450L, 440f, 504f)

        assertEquals(listOf(RemoteDesktopGestureAction.NAVIGATE_FORWARD), h.actions)
        assertTrue(TouchpadHapticKind.BACK_FORWARD_DETENT in h.haptics)
    }

    @Test
    fun twoFingerSlowHorizontalVerticalAndDiagonalScrollsNeverHijackIntoBackForward() {
        val density = 2f
        val classifier = TwoFingerBackForwardClassifier(density)

        // Slow horizontal scroll: 80dp (160px) over 300ms (267 dp/s < 320 dp/s) -> null
        classifier.start(500f, 500f, 0L)
        assertNull(classifier.onMove(660f, 500f, 300L))
        assertFalse(classifier.isTriggered)

        // Over-time horizontal scroll: 100dp (200px) over 350ms (>= 320ms) -> null
        classifier.reset()
        classifier.start(500f, 500f, 0L)
        assertNull(classifier.onMove(700f, 500f, 350L))
        assertFalse(classifier.isTriggered)

        // Vertical scroll then horizontal curve -> verticalLatched blocks Back/Forward
        classifier.reset()
        classifier.start(500f, 500f, 0L)
        assertNull(classifier.onMove(510f, 540f, 40L)) // dy=20dp >= 16dp -> latches vertical
        assertTrue(classifier.isVerticalLatched)
        assertNull(classifier.onMove(720f, 504f, 120L))
        assertFalse(classifier.isTriggered)

        // Diagonal scroll: dx=80dp, dy=36dp (80 <= 2.4 * 36) -> null
        classifier.reset()
        classifier.start(500f, 500f, 0L)
        assertNull(classifier.onMove(660f, 572f, 120L))
        assertFalse(classifier.isTriggered)

        // Disabled flag in engine prevents Back/Forward even on crisp fast flick
        val h = Harness(density = 2f, config = TouchpadTuningConfig(twoFingerBackForwardEnabled = false))
        h.down1(0L, 300f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 10L, Triple(0, 300f, 500f), Triple(1, 380f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 120L, Triple(0, 480f, 502f), Triple(1, 560f, 502f))
        assertTrue(h.actions.isEmpty())
        assertTrue(h.scrolls.isNotEmpty())
    }

    // =========================================================================
    // 5. Preset 1 (MAC_NATIVE): Workspace Gestures, 3-Finger Drag, ROM Conflict
    // =========================================================================

    @Test
    fun macNativeThreeFingerWorkspaceGesturesAndTapMiddleClick() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.WORKSPACE_GESTURES
            )
        )

        fun threeFingerSwipe(baseT: Long, dxPx: Float, dyPx: Float) {
            h.down1(baseT, 400f, 500f)
            h.send(MotionEvent.ACTION_POINTER_DOWN, baseT + 10, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
            h.send(
                MotionEvent.ACTION_POINTER_DOWN,
                baseT + 20,
                Triple(0, 400f, 500f),
                Triple(1, 500f, 500f),
                Triple(2, 600f, 500f),
                actionIndex = 2
            )
            h.send(
                MotionEvent.ACTION_MOVE,
                baseT + 70,
                Triple(0, 400f + dxPx, 500f + dyPx),
                Triple(1, 500f + dxPx, 500f + dyPx),
                Triple(2, 600f + dxPx, 500f + dyPx)
            )
            h.send(
                MotionEvent.ACTION_POINTER_UP,
                baseT + 100,
                Triple(0, 400f + dxPx, 500f + dyPx),
                Triple(1, 500f + dxPx, 500f + dyPx),
                Triple(2, 600f + dxPx, 500f + dyPx),
                actionIndex = 2
            )
            h.send(
                MotionEvent.ACTION_POINTER_UP,
                baseT + 110,
                Triple(0, 400f + dxPx, 500f + dyPx),
                Triple(1, 500f + dxPx, 500f + dyPx),
                actionIndex = 1
            )
            h.up1(baseT + 120, 400f + dxPx, 500f + dyPx)
        }

        // 56dp @ 2x = 112px; swipe 140px in all 4 directions
        threeFingerSwipe(0L, -140f, 0f)   // Left -> NEXT
        threeFingerSwipe(200L, +140f, 0f) // Right -> PREV
        threeFingerSwipe(400L, 0f, -140f) // Up -> MISSION_CONTROL
        threeFingerSwipe(600L, 0f, +140f) // Down -> SHOW_DESKTOP_OR_EXPOSE

        // Short 3-finger tap (<280ms, <12dp) -> MIDDLE_CLICK
        threeFingerSwipe(800L, 4f, -3f)

        assertEquals(
            listOf(
                RemoteDesktopGestureAction.SWITCH_SPACE_NEXT,
                RemoteDesktopGestureAction.SWITCH_SPACE_PREV,
                RemoteDesktopGestureAction.MISSION_CONTROL,
                RemoteDesktopGestureAction.SHOW_DESKTOP_OR_EXPOSE,
                RemoteDesktopGestureAction.MIDDLE_CLICK
            ),
            h.actions
        )
        assertTrue("3-finger gestures must not emit spurious mouse buttons", h.buttons.isEmpty())
    }

    @Test
    fun macNativeThreeFingerDragIsMutuallyExclusiveWithWorkspaceAndHonorsDragLock() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.THREE_FINGER_DRAG,
                dragLockEnabled = true
            )
        )

        // Start 3-finger drag
        h.down1(0L, 400f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 10L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(
            MotionEvent.ACTION_POINTER_DOWN,
            20L,
            Triple(0, 400f, 500f),
            Triple(1, 500f, 500f),
            Triple(2, 600f, 500f),
            actionIndex = 2
        )
        // Large horizontal + vertical move (>56dp) MUST drag, NEVER fire workspace actions!
        h.send(
            MotionEvent.ACTION_MOVE,
            40L,
            Triple(0, 560f, 500f),
            Triple(1, 660f, 500f),
            Triple(2, 760f, 500f)
        )
        assertTrue(h.actions.isEmpty())
        assertEquals(listOf(RecordedButton("Left", true, true)), h.buttons)
        assertEquals(1, h.moveDeltas.size)
        assertTrue(h.moveDeltas[0].first > 0f)

        // Lift all 3 fingers -> enters 250ms Drag Lock
        h.send(MotionEvent.ACTION_POINTER_UP, 80L, Triple(0, 560f, 500f), Triple(1, 660f, 500f), Triple(2, 760f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_POINTER_UP, 90L, Triple(0, 560f, 500f), Triple(1, 660f, 500f), actionIndex = 1)
        h.up1(100L, 560f, 500f)
        assertEquals(1, h.buttons.size) // Still held!

        // Re-land 3 fingers within 250ms -> seamlessly continues dragging with ZERO drop!
        h.down1(200L, 300f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 212L, Triple(0, 300f, 500f), Triple(1, 400f, 500f), actionIndex = 1)
        h.send(
            MotionEvent.ACTION_POINTER_DOWN,
            224L,
            Triple(0, 300f, 500f),
            Triple(1, 400f, 500f),
            Triple(2, 500f, 500f),
            actionIndex = 2
        )
        h.send(
            MotionEvent.ACTION_MOVE,
            245L,
            Triple(0, 380f, 500f),
            Triple(1, 480f, 500f),
            Triple(2, 580f, 500f)
        )
        assertEquals(1, h.buttons.size) // Still just the single initial Left Down!
        assertEquals(2, h.moveDeltas.size)

        // Lift & let 250ms expire -> clean Left Up
        h.send(MotionEvent.ACTION_POINTER_UP, 280L, Triple(0, 380f, 500f), Triple(1, 480f, 500f), Triple(2, 580f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_POINTER_UP, 290L, Triple(0, 380f, 500f), Triple(1, 480f, 500f), actionIndex = 1)
        h.up1(300L, 380f, 500f)
        h.scheduler.advanceTo(550L)
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )
    }

    @Test
    fun threeFingerRomConflictFiresOnceAfterTwoConsecutiveCancelsAndResetsOnSuccess() {
        val h = Harness(density = 2f, config = TouchpadTuningConfig(preset = GesturePreset.MAC_NATIVE))

        fun canceledThreeFingerGesture(baseT: Long) {
            h.down1(baseT, 400f, 500f)
            h.send(MotionEvent.ACTION_POINTER_DOWN, baseT + 10, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
            h.send(
                MotionEvent.ACTION_POINTER_DOWN,
                baseT + 20,
                Triple(0, 400f, 500f),
                Triple(1, 500f, 500f),
                Triple(2, 600f, 500f),
                actionIndex = 2
            )
            // Chinese ROM often emits FLAG_CANCELED on POINTER_UP followed by ACTION_CANCEL in ONE gesture!
            h.send(
                MotionEvent.ACTION_POINTER_UP,
                baseT + 50,
                Triple(0, 400f, 500f),
                Triple(1, 500f, 500f),
                Triple(2, 600f, 500f),
                actionIndex = 2,
                canceled = true
            )
            h.cancel1(baseT + 55, 400f, 500f)
        }

        // Cancel #1 -> must count as only 1 even with POINTER_UP(FLAG_CANCELED) + ACTION_CANCEL
        canceledThreeFingerGesture(0L)
        assertEquals(0, h.romConflicts)

        // Successful 3-finger gesture resets the streak!
        h.down1(200L, 400f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 210L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 220L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_MOVE, 270L, Triple(0, 240f, 500f), Triple(1, 340f, 500f), Triple(2, 440f, 500f))
        h.up1(300L, 240f, 500f)
        assertEquals(0, h.romConflicts)

        // Two consecutive cancels now -> fires ONCE!
        canceledThreeFingerGesture(400L)
        assertEquals(0, h.romConflicts)
        canceledThreeFingerGesture(600L)
        assertEquals(1, h.romConflicts)

        // Third cancel does NOT spam callback again
        canceledThreeFingerGesture(800L)
        assertEquals(1, h.romConflicts)

        // release() resets detector so a future session can detect again
        h.engine.release()
        canceledThreeFingerGesture(1000L)
        canceledThreeFingerGesture(1200L)
        assertEquals(2, h.romConflicts)
    }

    // =========================================================================
    // 6. Preset 2 (CHORDED_MODIFIER)
    // =========================================================================

    @Test
    fun chordedModifierSimultaneousTwoFingerRemainsNormalScrollAndRightClick() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(preset = GesturePreset.CHORDED_MODIFIER)
        )

        // Simultaneous 2-finger tap (Finger 2 lands at 20ms < 220ms) -> Right Click, modifier never arms
        h.down1(0L, 300f, 400f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 20L, Triple(0, 300f, 400f), Triple(1, 420f, 400f), actionIndex = 1)
        h.send(MotionEvent.ACTION_POINTER_UP, 100L, Triple(0, 300f, 400f), Triple(1, 420f, 400f), actionIndex = 1)
        h.up1(110L, 300f, 400f)

        assertTrue(h.anchors.isEmpty())
        assertEquals(
            listOf(
                RecordedButton("Right", true, true),
                RecordedButton("Right", false, true)
            ),
            h.buttons
        )

        // Simultaneous 2-finger scroll (Finger 2 lands at 30ms < 220ms) -> smooth scroll
        h.clearRecorded()
        h.down1(300L, 300f, 400f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 330L, Triple(0, 300f, 400f), Triple(1, 420f, 400f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 370L, Triple(0, 300f, 480f), Triple(1, 420f, 480f))
        h.send(MotionEvent.ACTION_POINTER_UP, 400L, Triple(0, 300f, 480f), Triple(1, 420f, 480f), actionIndex = 1)
        h.up1(410L, 300f, 480f)

        assertTrue(h.anchors.isEmpty())
        assertTrue(h.scrolls.isNotEmpty())
        assertEquals("Began", h.scrolls.first().phase)
    }

    @Test
    fun chordedModifierHold220msArmsWithoutLeftDownAndFinger1MoveDragsWithDragLock() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.CHORDED_MODIFIER,
                dragLockEnabled = true
            )
        )

        // Hold stationary for 220ms -> arms modifier ring, NO Left Down yet!
        h.down1(0L, 300f, 400f)
        h.scheduler.advanceTo(219L)
        assertTrue(h.anchors.isEmpty())
        assertTrue(h.buttons.isEmpty())

        h.scheduler.advanceTo(220L)
        assertEquals(listOf(RecordedAnchor(true, 300f, 400f)), h.anchors)
        assertEquals(listOf(TouchpadHapticKind.MODIFIER_ARMED), h.haptics)
        assertTrue("220ms modifier arm must NOT press Left button yet", h.buttons.isEmpty())

        // Move Finger 1 alone beyond slop -> disarms ring, engages Left drag + MoveDelta!
        h.move1(250L, 360f, 400f)
        assertEquals(
            listOf(
                RecordedAnchor(true, 300f, 400f),
                RecordedAnchor(false, 300f, 400f)
            ),
            h.anchors
        )
        assertEquals(listOf(RecordedButton("Left", true, true)), h.buttons)
        assertEquals(1, h.moveDeltas.size)

        // Lift Finger 1 -> honors 250ms Drag Lock, then releases on timer expiry
        h.up1(300L, 360f, 400f)
        assertEquals(1, h.buttons.size)
        h.scheduler.advanceTo(550L)
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )

        // Armed Finger 1 lifting without moving clears ring and emits NO click
        h.clearRecorded()
        h.down1(700L, 300f, 400f)
        h.scheduler.advanceTo(920L)
        assertEquals(listOf(RecordedAnchor(true, 300f, 400f)), h.anchors)
        h.up1(950L, 300f, 400f)
        assertEquals(false, h.anchors.last().active)
        assertTrue(h.buttons.isEmpty())
    }

    @Test
    fun chordedModifierSecondaryWorkspaceSupportsRepeatedSwipesAndTapWhileAnchorStaysHeld() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.CHORDED_MODIFIER,
                chordedSecondaryRole = ChordedSecondaryRole.WORKSPACE_GESTURES
            )
        )

        // Arm Finger 1 at (200, 500)
        h.down1(0L, 200f, 500f, id = 0)
        h.scheduler.advanceTo(220L)
        assertEquals(listOf(RecordedAnchor(true, 200f, 500f)), h.anchors)

        // Finger 2 swipe Left -> SWITCH_SPACE_NEXT (48dp @ 2x = 96px)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 250L, Triple(0, 200f, 500f), Triple(1, 600f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 300L, Triple(0, 202f, 501f), Triple(1, 480f, 500f))
        h.send(MotionEvent.ACTION_POINTER_UP, 320L, Triple(0, 202f, 501f), Triple(1, 480f, 500f), actionIndex = 1)

        // Finger 2 lands AGAIN while Finger 1 stays down -> swipe Up -> MISSION_CONTROL
        h.send(MotionEvent.ACTION_POINTER_DOWN, 360L, Triple(0, 202f, 501f), Triple(2, 600f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 410L, Triple(0, 202f, 501f), Triple(2, 600f, 380f))
        h.send(MotionEvent.ACTION_POINTER_UP, 430L, Triple(0, 202f, 501f), Triple(2, 600f, 380f), actionIndex = 1)

        // Finger 2 lands AGAIN -> swipe Down -> SHOW_DESKTOP_OR_EXPOSE
        h.send(MotionEvent.ACTION_POINTER_DOWN, 470L, Triple(0, 202f, 501f), Triple(3, 600f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 520L, Triple(0, 202f, 501f), Triple(3, 600f, 620f))
        h.send(MotionEvent.ACTION_POINTER_UP, 540L, Triple(0, 202f, 501f), Triple(3, 600f, 620f), actionIndex = 1)

        // Finger 2 lands AGAIN -> short tap (<280ms, <14dp) -> MIDDLE_CLICK
        h.send(MotionEvent.ACTION_POINTER_DOWN, 580L, Triple(0, 202f, 501f), Triple(4, 600f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_POINTER_UP, 640L, Triple(0, 202f, 501f), Triple(4, 604f, 502f), actionIndex = 1)

        // Finger 1 finally lifts -> clears ring, zero stray clicks or drags
        h.up1(700L, 202f, 501f, id = 0)

        assertEquals(
            listOf(
                RemoteDesktopGestureAction.SWITCH_SPACE_NEXT,
                RemoteDesktopGestureAction.MISSION_CONTROL,
                RemoteDesktopGestureAction.SHOW_DESKTOP_OR_EXPOSE,
                RemoteDesktopGestureAction.MIDDLE_CLICK
            ),
            h.actions
        )
        assertTrue(h.buttons.isEmpty())
        assertEquals(false, h.anchors.last().active)
    }

    @Test
    fun chordedModifierPrecisionDragSupportsSecondaryDragLockAndReleasesWhenAnchorLifts() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.CHORDED_MODIFIER,
                chordedSecondaryRole = ChordedSecondaryRole.PRECISION_DRAG,
                dragLockEnabled = true
            )
        )

        // Arm Finger 1
        h.down1(0L, 150f, 500f, id = 0)
        h.scheduler.advanceTo(220L)
        assertTrue(h.buttons.isEmpty())

        // Finger 2 lands and drags -> Left Down + MoveDelta while Finger 1 stays anchored
        h.send(MotionEvent.ACTION_POINTER_DOWN, 250L, Triple(0, 150f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 270L, Triple(0, 150f, 500f), Triple(1, 550f, 520f))
        assertEquals(listOf(RecordedButton("Left", true, true)), h.buttons)
        assertEquals(1, h.moveDeltas.size)

        // Finger 2 lifts -> enters 250ms Drag Lock while Finger 1 stays down
        h.send(MotionEvent.ACTION_POINTER_UP, 300L, Triple(0, 150f, 500f), Triple(1, 550f, 520f), actionIndex = 1)
        assertEquals(1, h.buttons.size)

        // Finger 2 lands again within 250ms and continues dragging seamlessly!
        h.send(MotionEvent.ACTION_POINTER_DOWN, 400L, Triple(0, 150f, 500f), Triple(2, 400f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 420L, Triple(0, 150f, 500f), Triple(2, 460f, 500f))
        assertEquals(1, h.buttons.size) // Still same continuous Left Down!
        assertEquals(2, h.moveDeltas.size)

        // Finger 1 (anchor, index 0!) lifts BEFORE Finger 2 -> immediately clears ring & releases Left button!
        h.send(MotionEvent.ACTION_POINTER_UP, 460L, Triple(0, 150f, 500f), Triple(2, 460f, 500f), actionIndex = 0)
        assertEquals(false, h.anchors.last().active)
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )

        // Remaining Finger 2 moves & lifts -> completely ignored (no spurious move or click)
        h.move1(480L, 520f, 500f, id = 2)
        h.up1(500L, 520f, 500f, id = 2)
        assertEquals(2, h.buttons.size)
        assertEquals(2, h.moveDeltas.size)
    }

    @Test
    fun chordedModifierAndOneHandedCapsuleDisableThreeFingerCanvasGesturesAndRomConflict() {
        for (preset in listOf(GesturePreset.CHORDED_MODIFIER, GesturePreset.ONE_HANDED_CAPSULE)) {
            val h = Harness(
                density = 2f,
                config = TouchpadTuningConfig(
                    preset = preset,
                    threeFingerRole = ThreeFingerRole.WORKSPACE_GESTURES
                )
            )
            // 3-finger swipe & tap must be completely disabled on canvas
            h.down1(0L, 400f, 500f)
            h.send(MotionEvent.ACTION_POINTER_DOWN, 10L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
            h.send(MotionEvent.ACTION_POINTER_DOWN, 20L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f), actionIndex = 2)
            h.send(MotionEvent.ACTION_MOVE, 60L, Triple(0, 200f, 500f), Triple(1, 300f, 500f), Triple(2, 400f, 500f))
            h.up1(90L, 200f, 500f)
            assertTrue("Preset $preset must disable 3-finger swipe", h.actions.isEmpty())

            // Two 3-finger cancels must NOT fire ROM conflict outside MAC_NATIVE
            repeat(2) { idx ->
                val t = 200L + idx * 100L
                h.down1(t, 400f, 500f)
                h.send(MotionEvent.ACTION_POINTER_DOWN, t + 10, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
                h.send(MotionEvent.ACTION_POINTER_DOWN, t + 20, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f), actionIndex = 2)
                h.cancel1(t + 40, 400f, 500f)
            }
            assertEquals("Preset $preset must not report 3-finger ROM conflict", 0, h.romConflicts)
        }
    }

    // =========================================================================
    // 7. Backward Compatibility with Legacy Callbacks
    // =========================================================================

    @Test
    fun legacyCallbacksReceiveSpaceSwitchesAndDragModifierHapticsByDefault() {
        val scheduler = FakeGestureScheduler()
        val switchedSpaces = mutableListOf<Int>()
        var legacyHaptics = 0

        val engine = TouchpadGestureEngine(
            isDirectMode = { false },
            getViewportRect = { VideoViewportRect(0, 0, 1000, 1000) },
            onMoveDelta = { _, _ -> },
            onMoveAbsolute = { _, _ -> },
            onButton = { _, _, _, _, _ -> },
            onScroll = { _, _, _, _, _ -> },
            onHapticFeedback = { legacyHaptics += 1 },
            density = 2f,
            onSwitchSpace = { switchedSpaces.add(it) },
            config = TouchpadTuningConfig(preset = GesturePreset.MAC_NATIVE),
            scheduler = scheduler
        )

        // 3-finger swipe Left triggers legacy onSwitchSpace(+1)
        engine.processFingerTouchForTest(MotionEvent.ACTION_DOWN, 0, floatArrayOf(400f), floatArrayOf(500f), intArrayOf(0), 0L)
        engine.processFingerTouchForTest(MotionEvent.ACTION_POINTER_DOWN, 1, floatArrayOf(400f, 500f), floatArrayOf(500f, 500f), intArrayOf(0, 1), 10L)
        engine.processFingerTouchForTest(MotionEvent.ACTION_POINTER_DOWN, 2, floatArrayOf(400f, 500f, 600f), floatArrayOf(500f, 500f, 500f), intArrayOf(0, 1, 2), 20L)
        engine.processFingerTouchForTest(MotionEvent.ACTION_MOVE, 0, floatArrayOf(240f, 340f, 440f), floatArrayOf(500f, 500f, 500f), intArrayOf(0, 1, 2), 60L)
        engine.processFingerTouchForTest(MotionEvent.ACTION_UP, 0, floatArrayOf(240f), floatArrayOf(500f), intArrayOf(0), 90L)
        assertEquals(listOf(+1), switchedSpaces)

        // Hold-drag (350ms) triggers legacy onHapticFeedback() via DRAG_LOCK_ENGAGE default forwarding
        scheduler.setTime(200L)
        engine.processFingerTouchForTest(MotionEvent.ACTION_DOWN, 0, floatArrayOf(300f), floatArrayOf(300f), intArrayOf(0), 200L)
        scheduler.advanceTo(550L)
        assertEquals(1, legacyHaptics)

        // Switching to CHORDED_MODIFIER + 220ms hold triggers legacy onHapticFeedback() via MODIFIER_ARMED default forwarding
        engine.cancelActiveGestures()
        engine.updateConfig(TouchpadTuningConfig(preset = GesturePreset.CHORDED_MODIFIER))
        scheduler.setTime(700L)
        engine.processFingerTouchForTest(MotionEvent.ACTION_DOWN, 0, floatArrayOf(300f), floatArrayOf(300f), intArrayOf(0), 700L)
        scheduler.advanceTo(920L)
        assertEquals(2, legacyHaptics)
        assertTrue(abs(engine.currentConfig.pointerSpeed - 1.0f) < 0.001f)
    }

    // =========================================================================
    // 8. Edge Cases & Hot-Swap Hygiene
    // =========================================================================

    @Test
    fun hotSwapUpdateConfigScalesLivePointerSpeedAndReleasesPendingDragLockOrModifierAnchor() {
        val h = Harness(density = 2f, config = TouchpadTuningConfig(pointerSpeed = 1.0f))

        // Live pointerSpeed 1.0x vs 2.0x in engine
        h.down1(0L, 200f, 200f)
        h.move1(16L, 240f, 200f)
        h.up1(32L, 240f, 200f)
        val dx1x = h.moveDeltas.single().first

        h.clearRecorded()
        h.engine.updateConfig(TouchpadTuningConfig(pointerSpeed = 2.0f))
        h.down1(100L, 200f, 200f)
        h.move1(116L, 240f, 200f)
        h.up1(132L, 240f, 200f)
        val dx2x = h.moveDeltas.single().first
        assertEquals(dx1x * 2f, dx2x, 0.05f)

        // Disabling dragLockEnabled while Drag Lock timer is pending immediately releases Left button
        h.clearRecorded()
        h.engine.updateConfig(TouchpadTuningConfig(dragLockEnabled = true))
        h.down1(200L, 300f, 300f)
        h.scheduler.advanceTo(550L) // Hold-drag engaged
        h.up1(580L, 300f, 300f)     // Drag Lock pending
        assertEquals(1, h.buttons.size)
        h.engine.updateConfig(TouchpadTuningConfig(dragLockEnabled = false))
        assertEquals(2, h.buttons.size)
        assertFalse(h.buttons.last().down)

        // Switching preset away from CHORDED_MODIFIER clears active modifier ring cleanly
        h.clearRecorded()
        h.engine.updateConfig(TouchpadTuningConfig(preset = GesturePreset.CHORDED_MODIFIER))
        h.down1(700L, 300f, 300f)
        h.scheduler.advanceTo(920L)
        assertEquals(true, h.anchors.last().active)
        h.engine.updateConfig(TouchpadTuningConfig(preset = GesturePreset.ONE_HANDED_CAPSULE))
        assertEquals(false, h.anchors.last().active)

        // Switching preset away from MAC_NATIVE while 3-finger drag is active (even with threeFingerRole unchanged)
        // clears threeFingerDragActive and releases the held Left button immediately
        h.clearRecorded()
        h.engine.cancelActiveGestures()
        h.engine.updateConfig(
            TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.THREE_FINGER_DRAG
            )
        )
        h.down1(1000L, 400f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 1010L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 1020L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_MOVE, 1040L, Triple(0, 460f, 500f), Triple(1, 560f, 500f), Triple(2, 660f, 500f))
        assertEquals(listOf(RecordedButton("Left", true, true)), h.buttons)

        // Switch preset away from MAC_NATIVE while keeping threeFingerRole == THREE_FINGER_DRAG
        h.engine.updateConfig(
            TouchpadTuningConfig(
                preset = GesturePreset.ONE_HANDED_CAPSULE,
                threeFingerRole = ThreeFingerRole.THREE_FINGER_DRAG
            )
        )
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )

        // Further 3-finger movement (even if switched back to MAC_NATIVE mid-gesture) must not re-engage drag
        h.clearRecorded()
        h.send(MotionEvent.ACTION_MOVE, 1060L, Triple(0, 520f, 500f), Triple(1, 620f, 500f), Triple(2, 720f, 500f))
        h.engine.updateConfig(
            TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.THREE_FINGER_DRAG
            )
        )
        h.send(MotionEvent.ACTION_MOVE, 1080L, Triple(0, 580f, 500f), Triple(1, 680f, 500f), Triple(2, 780f, 500f))
        assertTrue("3-finger drag must remain inactive after switching preset away from MAC_NATIVE", h.buttons.isEmpty())
    }

    @Test
    fun threeFingerSlowHoldDiagonalAndAccidentalPalmDuringTwoFingerScrollNeverMisfire() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.WORKSPACE_GESTURES
            )
        )

        // 1. Slow 3-finger hold (>= 280ms) must NOT trigger MIDDLE_CLICK
        h.down1(0L, 400f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 10L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 20L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_POINTER_UP, 340L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_POINTER_UP, 350L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.up1(360L, 400f, 500f)
        assertTrue("Slow 3-finger hold must not fire MIDDLE_CLICK", h.actions.isEmpty())

        // 2. Ambiguous 45-degree 3-finger diagonal must NOT fire swipe or MIDDLE_CLICK
        h.clearRecorded()
        h.down1(500L, 400f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 510L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 520L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_MOVE, 570L, Triple(0, 540f, 640f), Triple(1, 640f, 640f), Triple(2, 740f, 640f))
        h.send(MotionEvent.ACTION_POINTER_UP, 590L, Triple(0, 540f, 640f), Triple(1, 640f, 640f), Triple(2, 740f, 640f), actionIndex = 2)
        h.send(MotionEvent.ACTION_POINTER_UP, 600L, Triple(0, 540f, 640f), Triple(1, 640f, 640f), actionIndex = 1)
        h.up1(610L, 540f, 640f)
        assertTrue("Ambiguous 45-deg diagonal must not trigger workspace action", h.actions.isEmpty())

        // 3. Brief accidental 3rd palm touch lifted during 2-finger scroll re-anchors scroll with NO false MIDDLE_CLICK
        h.clearRecorded()
        h.down1(800L, 400f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 810L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 820L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 850f, 850f), actionIndex = 2)
        h.send(MotionEvent.ACTION_POINTER_UP, 845L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 850f, 850f), actionIndex = 2)
        h.send(MotionEvent.ACTION_MOVE, 880L, Triple(0, 400f, 580f), Triple(1, 500f, 580f))
        h.send(MotionEvent.ACTION_POINTER_UP, 910L, Triple(0, 400f, 580f), Triple(1, 500f, 580f), actionIndex = 1)
        h.up1(920L, 400f, 580f)
        assertTrue("Accidental 3rd finger during 2-finger scroll must not fire MIDDLE_CLICK", h.actions.isEmpty())
        assertTrue("2-finger scroll should seamlessly resume after accidental 3rd finger lifts", h.scrolls.isNotEmpty())
    }

    @Test
    fun twoFingerPinchNeverTriggersBackForwardAndOneHandedCapsuleSupportsDragLockAndBackForward() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.ONE_HANDED_CAPSULE,
                dragLockEnabled = true,
                twoFingerBackForwardEnabled = true
            )
        )

        // 1. Pinch-to-zoom never fires Back/Forward even with fast span change
        h.down1(0L, 450f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 10L, Triple(0, 450f, 500f), Triple(1, 550f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 60L, Triple(0, 350f, 500f), Triple(1, 650f, 500f))
        h.send(MotionEvent.ACTION_POINTER_UP, 90L, Triple(0, 350f, 500f), Triple(1, 650f, 500f), actionIndex = 1)
        h.up1(100L, 350f, 500f)
        assertTrue("Pinch should emit scale delta", h.pinchDeltas.isNotEmpty())
        assertTrue("Pinch must never trigger Back/Forward", h.actions.isEmpty())

        // 2. ONE_HANDED_CAPSULE supports crisp 2-finger Back/Forward
        h.clearRecorded()
        h.down1(200L, 300f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 210L, Triple(0, 300f, 500f), Triple(1, 380f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 310L, Triple(0, 470f, 504f), Triple(1, 550f, 504f))
        h.send(MotionEvent.ACTION_POINTER_UP, 330L, Triple(0, 470f, 504f), Triple(1, 550f, 504f), actionIndex = 1)
        h.up1(340L, 470f, 504f)
        assertEquals(listOf(RemoteDesktopGestureAction.NAVIGATE_BACK), h.actions)

        // 3. ONE_HANDED_CAPSULE supports 250ms Drag Lock on Hold-Drag
        h.clearRecorded()
        h.down1(500L, 300f, 500f)
        h.scheduler.advanceTo(850L)
        h.up1(880L, 300f, 500f)
        assertEquals(1, h.buttons.size)
        h.scheduler.advanceTo(1130L)
        assertEquals(2, h.buttons.size)
        assertFalse(h.buttons.last().down)
    }

    @Test
    fun threeFingerDragLockReleasesCleanlyWhenInterruptedByTwoFingerScrollOrTapCancel() {
        val h = Harness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.THREE_FINGER_DRAG,
                dragLockEnabled = true
            )
        )

        // Engage 3-finger drag and lift into 250ms Drag Lock
        h.down1(0L, 400f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 10L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 20L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_MOVE, 40L, Triple(0, 460f, 500f), Triple(1, 560f, 500f), Triple(2, 660f, 500f))
        h.send(MotionEvent.ACTION_POINTER_UP, 60L, Triple(0, 460f, 500f), Triple(1, 560f, 500f), Triple(2, 660f, 500f), actionIndex = 2)
        h.send(MotionEvent.ACTION_POINTER_UP, 70L, Triple(0, 460f, 500f), Triple(1, 560f, 500f), actionIndex = 1)
        h.up1(80L, 460f, 500f)
        assertEquals(1, h.buttons.size)

        // Within 250ms, user puts 2 fingers down and scrolls instead of 3-finger re-dragging -> releases Left button cleanly!
        h.down1(150L, 400f, 500f)
        h.send(MotionEvent.ACTION_POINTER_DOWN, 165L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        h.send(MotionEvent.ACTION_MOVE, 200L, Triple(0, 400f, 580f), Triple(1, 500f, 580f))
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )
        assertTrue(h.scrolls.isNotEmpty())
    }

    @Test
    fun velocityFilterSmoothsDtJitterAndMicroMoveStartsAtThreeDpWhileKeepingTap() {
        val filter = TouchpadVelocityFilter()
        val v0 = filter.filter(distDp = 2.0f, dtMs = 8L, eventTimeMs = 100L) // 250 dp/s
        val vSpike = filter.filter(distDp = 2.0f, dtMs = 2L, eventTimeMs = 102L) // clamped dt=4ms -> 500 dp/s raw
        assertTrue("EMA must damp sudden dt jitter spike (v0=$v0 vSpike=$vSpike)", vSpike < 380f && vSpike > v0)

        // Gap > 80ms resets filter cleanly
        val vAfterGap = filter.filter(distDp = 1.0f, dtMs = 10L, eventTimeMs = 250L)
        assertEquals(100f, vAfterGap, 1e-2f)

        // At density=2f: pointerMoveSlopPx = 6px (3dp), touchSlopPx = 12px (6dp).
        // Moving 8px starts pointer motion immediately without firing a fake drag,
        // and lifting still registers a clean tap click.
        val h = Harness(density = 2f)
        h.down1(0L, 500f, 500f)
        h.move1(16L, 508f, 500f)
        assertEquals(1, h.moveDeltas.size)
        h.up1(40L, 508f, 500f)
        assertEquals(
            listOf(RecordedButton("Left", true, true), RecordedButton("Left", false, true)),
            h.buttons
        )
    }

    @Test
    fun historicalMoveSamplesAreSummedForHighRateTouchAndPreservedForStylusStrokes() {
        // 1. 360Hz curved 1-finger move batch: intermediate historical sample crosses slop and
        //    curved arc length boosts velocity cleanly while emitting ONE summed onMoveDelta.
        val h = Harness(density = 2f)
        h.down1(0L, 500f, 500f)
        val ok = h.engine.processFingerMoveBatchForTest(
            xsBatch = arrayOf(floatArrayOf(510f), floatArrayOf(520f), floatArrayOf(530f)),
            ysBatch = arrayOf(floatArrayOf(515f), floatArrayOf(500f), floatArrayOf(510f)),
            ids = intArrayOf(0),
            eventTimesMs = longArrayOf(3L, 6L, 9L)
        )
        assertTrue(ok)
        assertEquals("Batched 360Hz move must emit ONE summed delta per VSYNC frame", 1, h.moveDeltas.size)
        val (dxSum, dySum) = h.moveDeltas[0]
        assertTrue("Summed X displacement must be positive (got $dxSum)", dxSum > 0f)
        assertTrue("Summed Y displacement must be positive (got $dySum)", dySum > 0f)
        assertEquals(3.0f, dxSum / dySum, 0.05f)

        // 2. 2-finger historical scroll batch emits ONE summed scroll covering all sub-frame samples.
        val h2 = Harness(density = 2f)
        h2.down1(0L, 400f, 500f)
        h2.send(MotionEvent.ACTION_POINTER_DOWN, 10L, Triple(0, 400f, 500f), Triple(1, 500f, 500f), actionIndex = 1)
        assertTrue(
            h2.engine.processFingerMoveBatchForTest(
                xsBatch = arrayOf(
                    floatArrayOf(400f, 500f),
                    floatArrayOf(400f, 500f),
                    floatArrayOf(400f, 500f)
                ),
                ysBatch = arrayOf(
                    floatArrayOf(530f, 530f),
                    floatArrayOf(555f, 555f),
                    floatArrayOf(580f, 580f)
                ),
                ids = intArrayOf(0, 1),
                eventTimesMs = longArrayOf(13L, 16L, 19L)
            )
        )
        assertEquals("Batched 2-finger scroll must emit ONE summed scroll", 1, h2.scrolls.size)
        assertEquals("Began", h2.scrolls[0].phase)
        assertTrue("Scroll dy must include full 80px travel", h2.scrolls[0].dy > 80f)

        // 3. 240-360Hz stylus historical ink samples are ALL delivered with exact pressure & immediate=true.
        val stylusSamples = mutableListOf<Triple<Float, Float, Float>>()
        val stylusImmediateFlags = mutableListOf<Boolean>()
        val stylusEngine = TouchpadGestureEngine(
            isDirectMode = { false },
            getViewportRect = { VideoViewportRect(0, 0, 1000, 1000) },
            onMoveDelta = { _, _ -> },
            onMoveAbsolute = { _, _ -> },
            onButton = { _, _, _, _, _ -> },
            onScroll = { _, _, _, _, _ -> },
            density = 2f,
            onStylus = { nx, ny, pressure, _, _, _, immediate ->
                stylusSamples.add(Triple(nx, ny, pressure))
                stylusImmediateFlags.add(immediate)
            },
            scheduler = FakeGestureScheduler()
        )
        assertTrue(
            stylusEngine.processStylusMoveBatchForTest(
                xs = floatArrayOf(100f, 200f, 300f),
                ys = floatArrayOf(400f, 450f, 500f),
                pressures = floatArrayOf(0.25f, 0.50f, 0.75f),
                tilts = floatArrayOf(0f, 0f, 0f),
                orientations = floatArrayOf(0f, 0f, 0f),
                eventTimesMs = longArrayOf(103L, 106L, 109L)
            )
        )
        assertEquals(3, stylusSamples.size)
        assertEquals(0.1f, stylusSamples[0].first, 1e-4f)
        assertEquals(0.2f, stylusSamples[1].first, 1e-4f)
        assertEquals(0.3f, stylusSamples[2].first, 1e-4f)
        assertEquals(0.25f, stylusSamples[0].third, 1e-4f)
        assertEquals(0.50f, stylusSamples[1].third, 1e-4f)
        assertEquals(0.75f, stylusSamples[2].third, 1e-4f)
        assertTrue(stylusImmediateFlags.all { it })
    }
}
