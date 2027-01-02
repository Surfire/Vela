package app.vela.android.os

import android.app.Application
import android.app.Notification
import android.app.NotificationManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.graphics.Rect
import android.os.Build
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.inputmethod.EditorInfo
import android.widget.FrameLayout
import androidx.test.core.app.ApplicationProvider
import app.vela.android.MainActivity
import app.vela.android.R
import app.vela.android.SessionActivity
import app.vela.android.applyCanvasSystemGestureExclusion
import app.vela.android.computeCanvasSystemGestureExclusionRects
import app.vela.android.session.ContainerLayoutDisposition
import app.vela.android.session.OrientationLayoutReconciler
import app.vela.android.session.SessionOrientationGeometry
import app.vela.android.input.ChordedSecondaryRole
import app.vela.android.input.GesturePreset
import app.vela.android.input.HardwareInputMapper
import app.vela.android.input.RemoteDesktopGestureAction
import app.vela.android.input.ThreeFingerRole
import app.vela.android.input.TouchpadGestureEngine
import app.vela.android.input.TouchpadHapticKind
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.input.VelaImeProxyView
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.prefs.VelaHostStore
import app.vela.android.service.VelaSessionService
import app.vela.android.transport.UsbTransportMode
import app.vela.android.ui.CollapsedHandleGestureEvent
import app.vela.android.ui.CollapsedHandleGestureMode
import app.vela.android.ui.CollapsedHandleGestureStateMachine
import app.vela.android.ui.CollapsedHandleGestureThresholds
import app.vela.android.ui.CollapsedHandleInwardActionMode
import app.vela.android.ui.DockHandleEdge
import app.vela.android.video.RemoteCursorOverlayView
import app.vela.android.video.VideoViewportRect
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.time.Duration

/**
 * Real Android framework OS-boundary integration tests running on Robolectric API 34:
 * 1. Real `android.view.MotionEvent` multi-pointer streams + real `Looper`/`Handler` timers
 *    through `TouchpadGestureEngine` across all 3 Gesture Engine 2.0 presets.
 * 2. Real `android.view.View.systemGestureExclusionRects` edge-Back protection (Issue #20)
 *    plus `CollapsedDockHandle` side-edge anti-hijack invariants.
 * 3. Real `VelaSessionService` foreground service channel creation, notification updates,
 *    API 34 `onTimeout()` compliance, stop-vs-start race guard, and teardown (Issue #15).
 * 4. Real Android `SharedPreferences` `VelaHostStore` persistence and dirty v0.6.2 `p2p:`
 *    fingerprint self-heal lifecycle alongside `VelaAppPrefs` USB transport mode (Issue #19).
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class AndroidOsBoundaryRobolectricTest {

    private lateinit var app: Application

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

    private class RealMotionEventHarness(
        var directMode: Boolean = false,
        density: Float = 2f,
        config: TouchpadTuningConfig = TouchpadTuningConfig.DEFAULT
    ) {
        val viewport = VideoViewportRect(0, 0, 1000, 1000)

        val moveDeltas = mutableListOf<Pair<Float, Float>>()
        val moveAbsolutes = mutableListOf<Pair<Float, Float>>()
        val buttons = mutableListOf<RecordedButton>()
        val scrolls = mutableListOf<RecordedScroll>()
        val actions = mutableListOf<RemoteDesktopGestureAction>()
        val haptics = mutableListOf<TouchpadHapticKind>()
        val anchors = mutableListOf<RecordedAnchor>()
        var romConflicts: Int = 0

        // Uses the real public production constructor (real AndroidTouchpadGestureScheduler ->
        // Handler(Looper.getMainLooper()) + Choreographer.getInstance()).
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
            onGestureAction = { actions.add(it) },
            onHapticEvent = { haptics.add(it) },
            onModifierAnchorChanged = { active, x, y -> anchors.add(RecordedAnchor(active, x, y)) },
            onThreeFingerRomConflict = { romConflicts += 1 },
            config = config
        )

        private var activeDownTimeMs: Long = 0L

        fun advanceMainLooper(deltaMs: Long) {
            if (deltaMs > 0L) {
                shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(deltaMs))
            }
        }

        fun dispatch(
            actionMasked: Int,
            pointers: List<Triple<Int, Float, Float>>,
            actionIndex: Int = 0,
            flags: Int = 0,
            advanceMs: Long = 0L
        ): Boolean {
            advanceMainLooper(advanceMs)
            val nowMs = SystemClock.uptimeMillis()
            if (actionMasked == MotionEvent.ACTION_DOWN) {
                activeDownTimeMs = nowMs
            }
            val event = obtainMultiTouchEvent(
                downTime = activeDownTimeMs,
                eventTime = nowMs,
                actionMasked = actionMasked,
                actionIndex = actionIndex,
                pointers = pointers,
                flags = flags
            )
            return try {
                assertEquals(actionMasked, event.actionMasked)
                assertEquals(pointers.size, event.pointerCount)
                if (actionMasked == MotionEvent.ACTION_POINTER_DOWN || actionMasked == MotionEvent.ACTION_POINTER_UP) {
                    assertEquals(actionIndex, event.actionIndex)
                }
                engine.onTouchEvent(event)
            } finally {
                event.recycle()
            }
        }

        fun clearRecorded() {
            moveDeltas.clear()
            moveAbsolutes.clear()
            buttons.clear()
            scrolls.clear()
            actions.clear()
            haptics.clear()
            anchors.clear()
        }
    }

    @Before
    fun setUp() {
        app = ApplicationProvider.getApplicationContext()
        app.getSharedPreferences(VelaHostStore.PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .clear()
            .commit()
        app.getSharedPreferences("vela_settings", Context.MODE_PRIVATE)
            .edit()
            .clear()
            .commit()
        VelaSessionService.recordStopGenerationForTest()
    }

    @After
    fun tearDown() {
        VelaSessionService.recordStopGenerationForTest()
        shadowOf(Looper.getMainLooper()).idle()
    }

    // =========================================================================
    // 1. Real android.view.MotionEvent Multi-Finger Gesture Engine 2.0
    // =========================================================================

    @Test
    fun preset1MacNativeRealMotionEventThreeFingerSwipesAndTapMiddleClick() {
        val h = RealMotionEventHarness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.WORKSPACE_GESTURES
            )
        )

        fun performThreeFingerGesture(dxPx: Float, dyPx: Float) {
            assertTrue(h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 400f, 500f)), advanceMs = 50L))
            assertTrue(
                h.dispatch(
                    MotionEvent.ACTION_POINTER_DOWN,
                    listOf(Triple(0, 400f, 500f), Triple(1, 500f, 500f)),
                    actionIndex = 1,
                    advanceMs = 10L
                )
            )
            assertTrue(
                h.dispatch(
                    MotionEvent.ACTION_POINTER_DOWN,
                    listOf(Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f)),
                    actionIndex = 2,
                    advanceMs = 10L
                )
            )
            assertTrue(
                h.dispatch(
                    MotionEvent.ACTION_MOVE,
                    listOf(
                        Triple(0, 400f + dxPx, 500f + dyPx),
                        Triple(1, 500f + dxPx, 500f + dyPx),
                        Triple(2, 600f + dxPx, 500f + dyPx)
                    ),
                    advanceMs = 45L
                )
            )
            assertTrue(
                h.dispatch(
                    MotionEvent.ACTION_POINTER_UP,
                    listOf(
                        Triple(0, 400f + dxPx, 500f + dyPx),
                        Triple(1, 500f + dxPx, 500f + dyPx),
                        Triple(2, 600f + dxPx, 500f + dyPx)
                    ),
                    actionIndex = 2,
                    advanceMs = 20L
                )
            )
            assertTrue(
                h.dispatch(
                    MotionEvent.ACTION_POINTER_UP,
                    listOf(
                        Triple(0, 400f + dxPx, 500f + dyPx),
                        Triple(1, 500f + dxPx, 500f + dyPx)
                    ),
                    actionIndex = 1,
                    advanceMs = 10L
                )
            )
            assertTrue(
                h.dispatch(
                    MotionEvent.ACTION_UP,
                    listOf(Triple(0, 400f + dxPx, 500f + dyPx)),
                    advanceMs = 10L
                )
            )
        }

        // 56dp @ density=2f is 112px -> 140px clearly triggers horizontal/vertical workspace swipes.
        performThreeFingerGesture(dxPx = -140f, dyPx = 0f)
        performThreeFingerGesture(dxPx = +140f, dyPx = 0f)
        performThreeFingerGesture(dxPx = 0f, dyPx = -140f)
        performThreeFingerGesture(dxPx = 0f, dyPx = +140f)
        // Quick 3-finger tap (<280ms, <12dp) -> Middle Click.
        performThreeFingerGesture(dxPx = 3f, dyPx = -2f)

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
        assertEquals(5, h.haptics.count { it == TouchpadHapticKind.GESTURE_TRIGGER })
        assertTrue("3-finger gestures must not leak stray mouse clicks", h.buttons.isEmpty())
        h.engine.release()
    }

    @Test
    fun preset1MacNativeRealMotionEventRomCancelHijackTriggersSuggestionOnce() {
        val h = RealMotionEventHarness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.WORKSPACE_GESTURES
            )
        )

        fun dispatchRomCanceledThreeFingerGesture(includePointerUpFlagCanceled: Boolean) {
            h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 350f, 500f)), advanceMs = 60L)
            h.dispatch(
                MotionEvent.ACTION_POINTER_DOWN,
                listOf(Triple(0, 350f, 500f), Triple(1, 450f, 500f)),
                actionIndex = 1,
                advanceMs = 10L
            )
            h.dispatch(
                MotionEvent.ACTION_POINTER_DOWN,
                listOf(Triple(0, 350f, 500f), Triple(1, 450f, 500f), Triple(2, 550f, 500f)),
                actionIndex = 2,
                advanceMs = 10L
            )
            if (includePointerUpFlagCanceled) {
                // Chinese ROMs commonly deliver POINTER_UP(FLAG_CANCELED) then ACTION_CANCEL for one hijack.
                h.dispatch(
                    MotionEvent.ACTION_POINTER_UP,
                    listOf(Triple(0, 350f, 500f), Triple(1, 450f, 500f), Triple(2, 550f, 500f)),
                    actionIndex = 2,
                    flags = MotionEvent.FLAG_CANCELED,
                    advanceMs = 25L
                )
            }
            h.dispatch(
                MotionEvent.ACTION_CANCEL,
                listOf(Triple(0, 350f, 500f)),
                advanceMs = 10L
            )
        }

        // 1st ROM hijack (even with FLAG_CANCELED + ACTION_CANCEL) must count as only 1 cancel.
        dispatchRomCanceledThreeFingerGesture(includePointerUpFlagCanceled = true)
        assertEquals(0, h.romConflicts)

        // A successful 3-finger swipe resets the consecutive cancel streak.
        h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 400f, 500f)), advanceMs = 60L)
        h.dispatch(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(Triple(0, 400f, 500f), Triple(1, 500f, 500f)),
            actionIndex = 1,
            advanceMs = 10L
        )
        h.dispatch(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f)),
            actionIndex = 2,
            advanceMs = 10L
        )
        h.dispatch(
            MotionEvent.ACTION_MOVE,
            listOf(Triple(0, 240f, 500f), Triple(1, 340f, 500f), Triple(2, 440f, 500f)),
            advanceMs = 40L
        )
        h.dispatch(MotionEvent.ACTION_UP, listOf(Triple(0, 240f, 500f)), advanceMs = 20L)
        assertEquals(listOf(RemoteDesktopGestureAction.SWITCH_SPACE_NEXT), h.actions)
        assertEquals(0, h.romConflicts)

        // Two consecutive ROM ACTION_CANCEL hijacks now trigger the Preset 2 suggestion exactly once.
        dispatchRomCanceledThreeFingerGesture(includePointerUpFlagCanceled = false)
        assertEquals(0, h.romConflicts)
        dispatchRomCanceledThreeFingerGesture(includePointerUpFlagCanceled = true)
        assertEquals(1, h.romConflicts)

        // A third consecutive cancel must not spam the suggestion callback.
        dispatchRomCanceledThreeFingerGesture(includePointerUpFlagCanceled = false)
        assertEquals(1, h.romConflicts)
        h.engine.release()
    }

    @Test
    fun preset2ChordedAnchorRealMotionEventArmsViaMainLooperSupportsDragAndTwoFingerSwipes() {
        val h = RealMotionEventHarness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.CHORDED_MODIFIER,
                chordedSecondaryRole = ChordedSecondaryRole.WORKSPACE_GESTURES,
                dragLockEnabled = true
            )
        )

        // Part A: Single-finger stationary hold past 220ms threshold on real main Looper ->
        // MODIFIER_ARMED haptic + anchor ring -> drag + 250ms Drag Lock timeout release.
        h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 280f, 420f)), advanceMs = 20L)
        h.advanceMainLooper(TouchpadGestureEngine.MODIFIER_ARM_DELAY_MS - 1L)
        assertTrue("Anchor must not arm before 220ms threshold", h.anchors.isEmpty())
        assertTrue(h.haptics.isEmpty())
        assertTrue(h.buttons.isEmpty())

        h.advanceMainLooper(1L)
        assertEquals(listOf(RecordedAnchor(true, 280f, 420f)), h.anchors)
        assertEquals(listOf(TouchpadHapticKind.MODIFIER_ARMED), h.haptics)
        assertTrue("Arming modifier anchor must not press Left button yet", h.buttons.isEmpty())

        // Moving anchored Finger 1 alone disarms ring and engages Left drag.
        h.dispatch(MotionEvent.ACTION_MOVE, listOf(Triple(0, 350f, 420f)), advanceMs = 25L)
        assertEquals(false, h.anchors.last().active)
        assertTrue(TouchpadHapticKind.DRAG_LOCK_ENGAGE in h.haptics)
        assertEquals(listOf(RecordedButton("Left", true, true)), h.buttons)
        assertTrue(h.moveDeltas.isNotEmpty())

        // Lifting Finger 1 enters 250ms Drag Lock on real main Looper, then releases cleanly.
        h.dispatch(MotionEvent.ACTION_UP, listOf(Triple(0, 350f, 420f)), advanceMs = 25L)
        h.advanceMainLooper(TouchpadGestureEngine.DRAG_LOCK_TIMEOUT_MS - 1L)
        assertEquals("Drag Lock must still hold Left Down at 249ms", 1, h.buttons.size)
        h.advanceMainLooper(1L)
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )

        // Part B: Hold Finger 1 until anchored, then perform 2nd-finger workspace swipes & tap
        // using at most 2 simultaneous pointers (never needing 3 fingers).
        h.clearRecorded()
        h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 200f, 500f)), advanceMs = 50L)
        h.advanceMainLooper(TouchpadGestureEngine.MODIFIER_ARM_DELAY_MS)
        assertEquals(listOf(TouchpadHapticKind.MODIFIER_ARMED), h.haptics)
        assertEquals(true, h.anchors.last().active)

        // 2nd finger swipe Left (-120px = -60dp > 48dp chorded threshold) -> SWITCH_SPACE_NEXT
        h.dispatch(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(Triple(0, 200f, 500f), Triple(1, 620f, 500f)),
            actionIndex = 1,
            advanceMs = 20L
        )
        h.dispatch(
            MotionEvent.ACTION_MOVE,
            listOf(Triple(0, 202f, 501f), Triple(1, 500f, 500f)),
            advanceMs = 35L
        )
        h.dispatch(
            MotionEvent.ACTION_POINTER_UP,
            listOf(Triple(0, 202f, 501f), Triple(1, 500f, 500f)),
            actionIndex = 1,
            advanceMs = 20L
        )

        // 2nd finger swipe Up (-120px) -> MISSION_CONTROL
        h.dispatch(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(Triple(0, 202f, 501f), Triple(2, 620f, 500f)),
            actionIndex = 1,
            advanceMs = 25L
        )
        h.dispatch(
            MotionEvent.ACTION_MOVE,
            listOf(Triple(0, 202f, 501f), Triple(2, 620f, 380f)),
            advanceMs = 35L
        )
        h.dispatch(
            MotionEvent.ACTION_POINTER_UP,
            listOf(Triple(0, 202f, 501f), Triple(2, 620f, 380f)),
            actionIndex = 1,
            advanceMs = 20L
        )

        // 2nd finger quick tap -> MIDDLE_CLICK
        h.dispatch(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(Triple(0, 202f, 501f), Triple(3, 620f, 500f)),
            actionIndex = 1,
            advanceMs = 25L
        )
        h.dispatch(
            MotionEvent.ACTION_POINTER_UP,
            listOf(Triple(0, 202f, 501f), Triple(3, 623f, 502f)),
            actionIndex = 1,
            advanceMs = 45L
        )

        // Lift Finger 1 -> clears anchor ring with zero stray clicks.
        h.dispatch(MotionEvent.ACTION_UP, listOf(Triple(0, 202f, 501f)), advanceMs = 30L)
        assertEquals(
            listOf(
                RemoteDesktopGestureAction.SWITCH_SPACE_NEXT,
                RemoteDesktopGestureAction.MISSION_CONTROL,
                RemoteDesktopGestureAction.MIDDLE_CLICK
            ),
            h.actions
        )
        assertEquals(false, h.anchors.last().active)
        assertTrue("Chorded workspace gestures must not press Left/Right mouse buttons", h.buttons.isEmpty())

        // Part C: Chorded 2nd-finger Precision Drag releases immediately when Finger 1 anchor lifts.
        h.clearRecorded()
        h.engine.updateConfig(
            TouchpadTuningConfig(
                preset = GesturePreset.CHORDED_MODIFIER,
                chordedSecondaryRole = ChordedSecondaryRole.PRECISION_DRAG,
                dragLockEnabled = true
            )
        )
        h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 160f, 500f)), advanceMs = 40L)
        h.advanceMainLooper(TouchpadGestureEngine.MODIFIER_ARM_DELAY_MS)
        h.dispatch(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(Triple(0, 160f, 500f), Triple(1, 520f, 500f)),
            actionIndex = 1,
            advanceMs = 20L
        )
        h.dispatch(
            MotionEvent.ACTION_MOVE,
            listOf(Triple(0, 160f, 500f), Triple(1, 590f, 515f)),
            advanceMs = 20L
        )
        assertEquals(listOf(RecordedButton("Left", true, true)), h.buttons)
        assertTrue(h.moveDeltas.isNotEmpty())
        // Lifting anchor pointer (index 0) releases Left button and clears anchor ring immediately.
        h.dispatch(
            MotionEvent.ACTION_POINTER_UP,
            listOf(Triple(0, 160f, 500f), Triple(1, 590f, 515f)),
            actionIndex = 0,
            advanceMs = 20L
        )
        h.dispatch(MotionEvent.ACTION_UP, listOf(Triple(1, 590f, 515f)), advanceMs = 20L)
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )
        assertEquals(false, h.anchors.last().active)
        h.engine.release()
    }

    @Test
    fun preset3OneHandedMinimalRealMotionEventDisablesCanvasThreeFingerCleanly() {
        val h = RealMotionEventHarness(
            density = 2f,
            config = TouchpadTuningConfig(
                preset = GesturePreset.ONE_HANDED_CAPSULE,
                threeFingerRole = ThreeFingerRole.WORKSPACE_GESTURES,
                scrollInertiaEnabled = false
            )
        )

        // 3-finger horizontal/vertical swipes and 3-finger tap are completely disabled on canvas.
        for ((dx, dy) in listOf(-160f to 0f, +160f to 0f, 0f to -160f, 0f to +160f, 2f to 2f)) {
            h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 400f, 500f)), advanceMs = 40L)
            h.dispatch(
                MotionEvent.ACTION_POINTER_DOWN,
                listOf(Triple(0, 400f, 500f), Triple(1, 500f, 500f)),
                actionIndex = 1,
                advanceMs = 10L
            )
            h.dispatch(
                MotionEvent.ACTION_POINTER_DOWN,
                listOf(Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f)),
                actionIndex = 2,
                advanceMs = 10L
            )
            h.dispatch(
                MotionEvent.ACTION_MOVE,
                listOf(
                    Triple(0, 400f + dx, 500f + dy),
                    Triple(1, 500f + dx, 500f + dy),
                    Triple(2, 600f + dx, 500f + dy)
                ),
                advanceMs = 40L
            )
            h.dispatch(MotionEvent.ACTION_UP, listOf(Triple(0, 400f + dx, 500f + dy)), advanceMs = 20L)
        }
        assertTrue("Preset 3 must disable all canvas 3-finger actions", h.actions.isEmpty())
        assertTrue("Preset 3 must not emit mouse clicks from 3-finger contacts", h.buttons.isEmpty())

        // Repeated 3-finger ROM ACTION_CANCEL must never fire conflict banner outside MAC_NATIVE.
        repeat(3) {
            h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 400f, 500f)), advanceMs = 40L)
            h.dispatch(
                MotionEvent.ACTION_POINTER_DOWN,
                listOf(Triple(0, 400f, 500f), Triple(1, 500f, 500f)),
                actionIndex = 1,
                advanceMs = 10L
            )
            h.dispatch(
                MotionEvent.ACTION_POINTER_DOWN,
                listOf(Triple(0, 400f, 500f), Triple(1, 500f, 500f), Triple(2, 600f, 500f)),
                actionIndex = 2,
                advanceMs = 10L
            )
            h.dispatch(MotionEvent.ACTION_CANCEL, listOf(Triple(0, 400f, 500f)), advanceMs = 20L)
        }
        assertEquals(0, h.romConflicts)

        // Clean 1-finger tap and 2-finger scroll continue working seamlessly on canvas.
        h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 300f, 300f)), advanceMs = 50L)
        h.dispatch(MotionEvent.ACTION_UP, listOf(Triple(0, 301f, 301f)), advanceMs = 50L)
        assertEquals(
            listOf(
                RecordedButton("Left", true, true),
                RecordedButton("Left", false, true)
            ),
            h.buttons
        )

        h.dispatch(MotionEvent.ACTION_DOWN, listOf(Triple(0, 400f, 400f)), advanceMs = 50L)
        h.dispatch(
            MotionEvent.ACTION_POINTER_DOWN,
            listOf(Triple(0, 400f, 400f), Triple(1, 500f, 400f)),
            actionIndex = 1,
            advanceMs = 10L
        )
        h.dispatch(
            MotionEvent.ACTION_MOVE,
            listOf(Triple(0, 400f, 480f), Triple(1, 500f, 480f)),
            advanceMs = 25L
        )
        h.dispatch(
            MotionEvent.ACTION_POINTER_UP,
            listOf(Triple(0, 400f, 480f), Triple(1, 500f, 480f)),
            actionIndex = 1,
            advanceMs = 20L
        )
        h.dispatch(MotionEvent.ACTION_UP, listOf(Triple(0, 400f, 480f)), advanceMs = 10L)
        assertEquals(listOf("Began", "Ended"), h.scrolls.map { it.phase })
        h.engine.release()
    }

    // =========================================================================
    // 2. Real View.systemGestureExclusionRects Edge-Back Protection (Issue #20)
    // =========================================================================

    @Test
    fun canvasSystemGestureExclusionRectsStrictlyEmptyAcrossAllPresetsWhenGamepadOff() {
        assertTrue("Robolectric test runs on API 29+", Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q)
        val canvasRoot = FrameLayout(app)

        val staleSideEdgeRects = listOf(
            Rect(0, 120, 64, 720),
            Rect(1016, 120, 1080, 720)
        )

        for (preset in GesturePreset.entries) {
            // Seed non-empty edge exclusion rects first to prove real View.systemGestureExclusionRects
            // mutation is actively cleared by SessionActivity's policy helper.
            canvasRoot.systemGestureExclusionRects = staleSideEdgeRects
            assertEquals(2, canvasRoot.systemGestureExclusionRects.size)

            assertEquals(
                emptyList<Rect>(),
                computeCanvasSystemGestureExclusionRects(preset = preset, virtualGamepadVisible = false)
            )
            applyCanvasSystemGestureExclusion(
                canvasRoot = canvasRoot,
                preset = preset,
                virtualGamepadVisible = false
            )
            assertEquals(
                "Canvas systemGestureExclusionRects must be empty for preset=$preset when gamepad is OFF",
                emptyList<Rect>(),
                canvasRoot.systemGestureExclusionRects
            )
        }
    }

    @Test
    fun collapsedDockHandleSideDockingNeverMapsInwardEdgeSwipeToMissionControlOrExpose() {
        val density = app.resources.displayMetrics.density.coerceAtLeast(1f)
        val thresholds = CollapsedHandleGestureThresholds.forDensity(density)
        val stepPx = thresholds.scrubStepPx(isLandscape = false)

        val machines = listOf(
            CollapsedHandleGestureStateMachine(
                thresholds = thresholds,
                allowMissionControlFallback = true,
                quickFlickMissionControlEnabled = true
            ),
            CollapsedHandleGestureStateMachine(
                thresholds = thresholds,
                inwardActionMode = CollapsedHandleInwardActionMode.MISSION_CONTROL_QUICK_SWIPE,
                allowMissionControlFallback = true,
                quickFlickMissionControlEnabled = true
            )
        )

        val inwardDeltaPx = thresholds.missionControlQuickFlickPx + 30f * density
        val containerW = 1080f
        val containerH = 2200f

        for (sm in machines) {
            for (edge in listOf(DockHandleEdge.LEFT, DockHandleEdge.RIGHT)) {
                val startX = if (edge == DockHandleEdge.LEFT) 12f else containerW - 12f
                val endX = if (edge == DockHandleEdge.LEFT) startX + inwardDeltaPx else startX - inwardDeltaPx
                val y = containerH * 0.5f

                for (itemCount in listOf(0, 1, 4)) {
                    sm.onPointerDown(startX, y, timeMs = 1000L, edge = edge)
                    val moveEv = sm.onPointerMove(
                        x = endX,
                        y = y,
                        initialIndex = 0,
                        stepPx = stepPx,
                        itemCount = itemCount,
                        containerWidth = containerW,
                        containerHeight = containerH
                    )
                    assertEquals(
                        "Side-docked handle on $edge (items=$itemCount) must ignore inward swipe to protect edge-Back",
                        CollapsedHandleGestureEvent.None,
                        moveEv
                    )
                    assertEquals(CollapsedHandleGestureMode.PRESSING, sm.mode)
                    val upEv = sm.onPointerUp(
                        x = endX,
                        y = y,
                        timeMs = 1090L,
                        containerWidth = containerW,
                        containerHeight = containerH
                    )
                    assertFalse(
                        "Side-docked handle on $edge must never emit TriggerMissionControl on release",
                        upEv is CollapsedHandleGestureEvent.TriggerMissionControl
                    )
                    assertFalse(
                        "Side-docked handle on $edge must never emit SwitcherCommitted on inward swipe",
                        upEv is CollapsedHandleGestureEvent.SwitcherCommitted
                    )
                }

                // Vertical along-edge swipe on side edges still switches Spaces cleanly.
                sm.onPointerDown(startX, y, timeMs = 2000L, edge = edge)
                val alongEv = sm.onPointerMove(
                    x = startX,
                    y = y - (thresholds.alongEdgeSwipePx + 20f * density),
                    initialIndex = 0,
                    stepPx = stepPx,
                    itemCount = 1,
                    containerWidth = containerW,
                    containerHeight = containerH
                )
                assertEquals(CollapsedHandleGestureEvent.SwitchSpace(+1), alongEv)
                sm.onPointerUp(startX, y - (thresholds.alongEdgeSwipePx + 20f * density), 2100L, containerW, containerH)
            }
        }

        // Control check: BOTTOM horizontal edge DOES trigger Mission Control in Preset 3 fallback mode.
        val bottomSm = machines.first()
        bottomSm.onPointerDown(containerW * 0.5f, containerH - 20f, timeMs = 3000L, edge = DockHandleEdge.BOTTOM)
        val bottomEv = bottomSm.onPointerMove(
            x = containerW * 0.5f,
            y = containerH - 20f - (thresholds.inwardOpenPx + 20f * density),
            initialIndex = 0,
            stepPx = stepPx,
            itemCount = 1,
            containerWidth = containerW,
            containerHeight = containerH
        )
        assertEquals(CollapsedHandleGestureEvent.TriggerMissionControl, bottomEv)
        bottomSm.onPointerCancel()
    }

    // =========================================================================
    // 3. Real VelaSessionService Foreground Service & Lifecycle (Issue #15)
    // =========================================================================

    @Test
    fun velaSessionServiceCreatesChannelStartsForegroundUpdatesHostAndStopsCleanlyOnApi34() {
        val notificationManager = app.getSystemService(NotificationManager::class.java)
        assertNotNull(notificationManager)

        // Start foreground service through production entrypoint to arm generation + desiredRunning.
        VelaSessionService.start(
            context = app,
            remoteAddr = "192.168.1.42:47890",
            hostName = "Studio Mac",
            standbyCount = 0
        )
        val startIntent = shadowOf(app).nextStartedService
        assertNotNull("VelaSessionService.start must enqueue a service Intent", startIntent)
        assertEquals(VelaSessionService.ACTION_START, startIntent.action)

        val controller = Robolectric.buildService(VelaSessionService::class.java, startIntent)
        val service = controller.create().startCommand(0, 1).get()
        val shadowService = shadowOf(service)

        // 1. NotificationChannel created cleanly on API 34.
        val channel = notificationManager.getNotificationChannel(VelaSessionService.CHANNEL_ID)
        assertNotNull("Expected Vela notification channel to be created", channel)
        assertEquals(NotificationManager.IMPORTANCE_LOW, channel.importance)
        assertEquals(null, channel.sound)
        assertFalse(channel.shouldVibrate())
        assertFalse(channel.canShowBadge())

        // 2. Foreground notification posted with active host status & disconnect action.
        assertTrue(VelaSessionService.isRunning)
        assertFalse(shadowService.isForegroundStopped)
        assertEquals(VelaSessionService.NOTIFICATION_ID, shadowService.lastForegroundNotificationId)
        assertEquals(ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC, service.foregroundServiceType)
        val initialNotification = shadowService.lastForegroundNotification
        assertNotNull(initialNotification)
        assertEquals(app.getString(R.string.service_notif_title), initialNotification.extras.getString(Notification.EXTRA_TITLE))
        assertEquals(app.getString(R.string.service_text_connected_format, "Studio Mac"), initialNotification.extras.getString(Notification.EXTRA_TEXT))
        assertTrue((initialNotification.flags and Notification.FLAG_ONGOING_EVENT) != 0)
        assertTrue(
            "Foreground notification must expose disconnect action",
            initialNotification.actions?.any { it.title?.toString() == app.getString(R.string.common_disconnect) } == true
        )

        // 3. Active-host status notification updates cleanly when switching hosts / standby count.
        VelaSessionService.start(
            context = app,
            remoteAddr = "100.64.0.42:47890",
            hostName = "RTX-Windows",
            standbyCount = 2
        )
        val updateIntent = shadowOf(app).nextStartedService
        assertNotNull(updateIntent)
        service.onStartCommand(updateIntent, 0, 2)

        assertTrue(VelaSessionService.isRunning)
        assertFalse(shadowService.isForegroundStopped)
        val updatedNotification = shadowService.lastForegroundNotification
        assertNotNull(updatedNotification)
        assertEquals(
            app.getString(R.string.service_text_connected_standby_format, "RTX-Windows", 2),
            updatedNotification.extras.getString(Notification.EXTRA_TEXT)
        )

        // 4. Clean stop via ACTION_STOP releases foreground state without leaking or throwing.
        val stopIntent = Intent(app, VelaSessionService::class.java).apply {
            action = VelaSessionService.ACTION_STOP
        }
        service.onStartCommand(stopIntent, 0, 3)

        assertFalse(VelaSessionService.isRunning)
        assertTrue(shadowService.isForegroundStopped)
        assertTrue(shadowService.notificationShouldRemoved)
        assertNull(shadowService.lastForegroundNotification)
        assertTrue(shadowService.isStoppedBySelf)

        controller.destroy()
        assertFalse(VelaSessionService.isRunning)
    }

    @Test
    fun velaSessionServiceHandlesApi34TimeoutAndStopBeforeStartRaceCleanly() {
        // Subcase A: Android 14 (API 34) FGS onTimeout(startId) broadcasts timeout & stops cleanly.
        VelaSessionService.start(
            context = app,
            remoteAddr = "192.168.1.42:47890",
            hostName = "MacBook Pro",
            standbyCount = 1
        )
        val startIntent = shadowOf(app).nextStartedService
        val timeoutController = Robolectric.buildService(VelaSessionService::class.java, startIntent)
        val timeoutService = timeoutController.create().startCommand(0, 1).get()
        val shadowTimeoutService = shadowOf(timeoutService)
        assertTrue(VelaSessionService.isRunning)

        timeoutService.onTimeout(1)

        assertFalse(VelaSessionService.isRunning)
        assertTrue(shadowTimeoutService.isForegroundStopped)
        assertTrue(shadowTimeoutService.isStoppedBySelf)
        val broadcasts = shadowOf(app).broadcastIntents
        assertTrue(
            "onTimeout must broadcast ACTION_SERVICE_TIMEOUT to app package",
            broadcasts.any {
                it.action == VelaSessionService.ACTION_SERVICE_TIMEOUT && it.`package` == app.packageName
            }
        )
        timeoutController.destroy()

        // Subcase B: stop() races ahead of stale startForegroundService() delivery -> satisfies
        // startForeground() contract first and tears down immediately with zero crash.
        VelaSessionService.start(
            context = app,
            remoteAddr = "192.168.1.42:47890",
            hostName = "MacBook Pro",
            standbyCount = 0
        )
        val staleStartIntent = shadowOf(app).nextStartedService
        assertNotNull(staleStartIntent)
        VelaSessionService.stop(app)

        val raceController = Robolectric.buildService(VelaSessionService::class.java, staleStartIntent)
        val raceService = raceController.create().startCommand(0, 1).get()
        val shadowRaceService = shadowOf(raceService)

        assertEquals(
            "Stale start must still enter foreground (NOTIFICATION_ID) before stopping to satisfy Android 12-16 FGS contract",
            VelaSessionService.NOTIFICATION_ID,
            shadowRaceService.lastForegroundNotificationId
        )
        assertEquals(
            "Stale start must satisfy Android 14 dataSync FGS type before stopping",
            ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            raceService.foregroundServiceType
        )
        assertFalse(VelaSessionService.isRunning)
        assertTrue(shadowRaceService.isForegroundStopped)
        assertTrue(shadowRaceService.notificationShouldRemoved)
        assertNull(shadowRaceService.lastForegroundNotification)
        assertTrue(shadowRaceService.isStoppedBySelf)
        raceController.destroy()
    }

    // =========================================================================
    // 4. Real SharedPreferences VelaHostStore Persistence & Self-Heal (Issue #19)
    // =========================================================================

    @Test
    fun velaHostStoreRealSharedPreferencesSelfHealsDirtyV062P2pFingerprintsAndPreservesState() {
        val p2pHex67Source = "a1b2c3d4".repeat(8) // 64 hex chars
        val dirty67CharFp = "p2p$p2pHex67Source"  // 67 chars (v0.6.2 colon-stripped p2p:<64hex>)
        val p2pHex68Source = "f0e1d2c3".repeat(8) // 64 hex chars
        val dirty68CharFp = "p2p:$p2pHex68Source" // 68 chars (raw p2p:<64hex>)
        val existingWinP2p = "99887766".repeat(8)
        val realTlsFp = "1234567890abcdef".repeat(4)

        assertEquals(67, dirty67CharFp.length)
        assertEquals(68, dirty68CharFp.length)

        // Persist user's USB transport mode in real Android SharedPreferences ("vela_settings").
        VelaAppPrefs.setUsbTransportMode(app, UsbTransportMode.USB_ONLY)
        assertEquals(UsbTransportMode.USB_ONLY, VelaAppPrefs.getUsbTransportMode(app))

        // Write dirty v0.6.2 host entries directly to real Android SharedPreferences ("vela_hosts").
        val dirtyHostsArray = JSONArray().apply {
            put(
                JSONObject().apply {
                    put("id", "host-mac-v062")
                    put("name", "Studio M4 Max")
                    put("lan_ip", "192.168.1.42")
                    put("remote_ip", "100.64.0.12")
                    put("port", 47890)
                    put("fingerprint", dirty67CharFp)
                    put("p2p_endpoint_id", "")
                    put("host_os", "macos")
                    put("rfb_username", "alex")
                    put("last_connected_ms", 1734200000000L)
                    put("pairing_token", "pair-token-mac-001")
                    put("preferred_display_target", "virtual")
                    put("last_display_name", "Vela 虚拟屏")
                    put("last_session_outcome", "ok")
                }
            )
            put(
                JSONObject().apply {
                    put("id", "host-win-v062")
                    put("name", "RTX-Windows")
                    put("lan_ip", "192.168.1.88")
                    put("remote_ip", "100.64.0.88")
                    put("port", 47899)
                    put("fingerprint", dirty68CharFp)
                    put("p2p_endpoint_id", existingWinP2p)
                    put("host_os", "windows")
                    put("rfb_username", "")
                    put("last_connected_ms", 1734200005000L)
                    put("pairing_token", "pair-token-win-002")
                }
            )
        }
        val rawHostPrefs = app.getSharedPreferences(VelaHostStore.PREFS_NAME, Context.MODE_PRIVATE)
        assertTrue(
            rawHostPrefs.edit()
                .putString("hosts_json", dirtyHostsArray.toString())
                .putString("selected_host_id", "host-mac-v062")
                .putString("fingerprint", dirty67CharFp)
                .commit()
        )

        // Simulate cold restart: fresh VelaHostStore.load(context) reads straight from SharedPreferences.
        val coldSnapshot = VelaHostStore.load(app)
        assertEquals(2, coldSnapshot.hosts.size)
        assertEquals("host-mac-v062", coldSnapshot.selectedHostId)

        val healedMac = coldSnapshot.hosts.first { it.id == "host-mac-v062" }
        assertEquals("Dirty 67-char p2p<64hex> fingerprint must be stripped", "", healedMac.fingerprint)
        assertEquals("P2P endpoint ID must be rescued from dirty fingerprint", p2pHex67Source, healedMac.p2pEndpointId)
        assertEquals("Studio M4 Max", healedMac.name)
        assertEquals("192.168.1.42", healedMac.lanIp)
        assertEquals("100.64.0.12", healedMac.remoteIp)
        assertEquals(47890, healedMac.port)
        assertEquals("macos", healedMac.hostOs)
        assertEquals("alex", healedMac.rfbUsername)
        assertEquals(1734200000000L, healedMac.lastConnectedMs)
        assertEquals("pair-token-mac-001", healedMac.pairingToken)
        assertEquals("virtual", healedMac.preferredDisplayTarget)
        assertEquals("Vela 虚拟屏", healedMac.lastDisplayName)
        assertEquals("ok", healedMac.lastSessionOutcome)

        val healedWin = coldSnapshot.hosts.first { it.id == "host-win-v062" }
        assertEquals("Dirty 68-char p2p:<64hex> fingerprint must be stripped", "", healedWin.fingerprint)
        assertEquals("Existing non-blank p2p_endpoint_id must be preserved", existingWinP2p, healedWin.p2pEndpointId)
        assertEquals("192.168.1.88", healedWin.lanIp)
        assertEquals("100.64.0.88", healedWin.remoteIp)
        assertEquals(47899, healedWin.port)
        assertEquals("windows", healedWin.hostOs)
        assertEquals("pair-token-win-002", healedWin.pairingToken)

        // USB mode preference in real SharedPreferences remains untouched across host self-heal.
        assertEquals(UsbTransportMode.USB_ONLY, VelaAppPrefs.getUsbTransportMode(app))
        assertEquals(UsbTransportMode.USB_ONLY, VelaAppPrefs.loadHomeSnapshot(app).usbTransportMode)

        // Follow-up metadata update with a p2p:<64hex> string must NEVER re-corrupt fingerprint,
        // and persisting flushes the repaired JSON + legacy mirrored keys to SharedPreferences.
        val afterP2pTouch = VelaHostStore.updateHostMetadata(
            context = app,
            hostId = "host-mac-v062",
            fingerprint = "p2p:$p2pHex67Source",
            markConnectedNow = true
        )
        assertEquals("", afterP2pTouch.hosts.first { it.id == "host-mac-v062" }.fingerprint)
        assertEquals("", rawHostPrefs.getString("fingerprint", "MISSING"))
        assertEquals(p2pHex67Source, rawHostPrefs.getString("p2p_endpoint_id", ""))
        val persistedAfterHeal = JSONArray(rawHostPrefs.getString("hosts_json", "[]"))
        assertEquals("", persistedAfterHeal.getJSONObject(0).getString("fingerprint"))
        assertEquals(p2pHex67Source, persistedAfterHeal.getJSONObject(0).getString("p2p_endpoint_id"))

        // Once a real 64-hex TLS certificate fingerprint arrives (e.g. direct mTLS TOFU), it persists cleanly.
        VelaHostStore.updateHostMetadata(
            context = app,
            hostId = "host-mac-v062",
            fingerprint = realTlsFp
        )
        val reloaded = VelaHostStore.load(app)
        val finalMac = reloaded.hosts.first { it.id == "host-mac-v062" }
        assertEquals(realTlsFp, finalMac.fingerprint)
        assertEquals(p2pHex67Source, finalMac.p2pEndpointId)
        assertEquals("192.168.1.42", finalMac.lanIp)
        assertEquals("100.64.0.12", finalMac.remoteIp)
        assertEquals("pair-token-mac-001", finalMac.pairingToken)
        assertEquals(UsbTransportMode.USB_ONLY, VelaAppPrefs.getUsbTransportMode(app))
    }

    @Test
    fun velaHostStoreRealSharedPreferencesMigratesDirtyLegacySingleHostAndRewritesCleanly() {
        val p2pHex = "deadbeef".repeat(8)
        val rawHostPrefs = app.getSharedPreferences(VelaHostStore.PREFS_NAME, Context.MODE_PRIVATE)
        assertTrue(
            rawHostPrefs.edit()
                .putString("name", "Legacy Mac")
                .putString("lan_ip", "192.168.50.10")
                .putString("remote_ip", "100.64.0.9")
                .putString("port", "47890")
                .putString("fingerprint", "p2p:$p2pHex")
                .putString("rfb_username", "min")
                .commit()
        )
        VelaAppPrefs.setUsbTransportMode(app, UsbTransportMode.WIRELESS_FIRST)

        val migrated = VelaHostStore.load(app)
        assertEquals(1, migrated.hosts.size)
        val host = migrated.selectedHost
        assertNotNull(host)
        assertEquals("", host!!.fingerprint)
        assertEquals(p2pHex, host.p2pEndpointId)
        assertEquals("Legacy Mac", host.name)
        assertEquals("192.168.50.10", host.lanIp)
        assertEquals("100.64.0.9", host.remoteIp)
        assertEquals(47890, host.port)
        assertEquals("min", host.rfbUsername)

        // Legacy migration immediately rewrites clean mirrored keys + hosts_json to SharedPreferences.
        assertEquals("", rawHostPrefs.getString("fingerprint", "DIRTY"))
        assertEquals(p2pHex, rawHostPrefs.getString("p2p_endpoint_id", ""))
        assertNotNull(rawHostPrefs.getString("hosts_json", null))
        assertEquals(UsbTransportMode.WIRELESS_FIRST, VelaAppPrefs.getUsbTransportMode(app))
    }

    // =========================================================================
    // 5. Real Android IME InputConnection + updateSelection echo (v0.7.4 voice backspace fix)
    // =========================================================================

    @Test
    fun velaImeProxyViewVoiceCommitAndEditorDelegatedDelKeyConfirmSelectionWithoutDoubleDelete() {
        val committed = mutableListOf<String>()
        val backspaces = mutableListOf<Int>()
        val composing = mutableListOf<String>()
        val selectionUpdates = mutableListOf<List<Int>>()

        val imeView = VelaImeProxyView(
            context = app,
            onComposingChanged = { composing.add(it) },
            onCommitText = { committed.add(it) },
            onBackspace = { backspaces.add(it) },
            onEnter = {}
        ).apply {
            selectionUpdateObserverForTest = { s, e, cs, ce ->
                selectionUpdates.add(listOf(s, e, cs, ce))
            }
        }

        val attrs = EditorInfo()
        val ic = imeView.onCreateInputConnection(attrs)
        val initialSel = attrs.initialSelStart
        assertEquals(VelaImeProxyView.SENTINEL_DEFAULT_LENGTH, initialSel)
        assertEquals(initialSel, attrs.initialSelEnd)

        // 1. Voice input commits a 6-char Chinese utterance -> remote receives text once,
        //    local rolling sentinel advances by 6, and updateSelection echoes exact post-commit caret.
        assertTrue(ic.commitText("今天天气真好", 1))
        assertEquals(listOf("今天天气真好"), committed)
        val expectedAfterVoice = initialSel + 6
        assertEquals(listOf(expectedAfterVoice, expectedAfterVoice, -1, -1), selectionUpdates.last())

        // 2. Simulate editor-delegating IME (e.g. Metasequoia MSIME v0.9.0 ImeEditorDelete):
        //    reads before-cursor text, sends KEYCODE_DEL DOWN+UP, and checks BOTH immediate
        //    onUpdateSelection echo AND whether getTextBeforeCursor changed before deciding to
        //    fire its 500ms fallback deleteSurroundingText(1, 0).
        val beforeDel1 = ic.getTextBeforeCursor(1024, 0)?.toString().orEmpty()
        assertEquals(expectedAfterVoice, beforeDel1.length)
        val updatesBeforeDel1 = selectionUpdates.size

        val down1 = KeyEvent(
            0L, 0L, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DEL, 0, 0,
            KeyCharacterMap.VIRTUAL_KEYBOARD, 0,
            KeyEvent.FLAG_SOFT_KEYBOARD or KeyEvent.FLAG_KEEP_TOUCH_MODE
        )
        val up1 = KeyEvent(
            0L, 0L, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_DEL, 0, 0,
            KeyCharacterMap.VIRTUAL_KEYBOARD, 0,
            KeyEvent.FLAG_SOFT_KEYBOARD or KeyEvent.FLAG_KEEP_TOUCH_MODE
        )
        assertTrue(ic.sendKeyEvent(down1))
        assertTrue(ic.sendKeyEvent(up1))

        val afterDel1 = ic.getTextBeforeCursor(1024, 0)?.toString().orEmpty()
        val gotSelectionEcho = selectionUpdates.size > updatesBeforeDel1
        // Mirror MSIME ImeEditorDelete.checkIgnored(): only falls back to deleteSurroundingText
        // if NO updateSelection echo arrived AND getTextBeforeCursor stayed identical.
        if (!gotSelectionEcho && beforeDel1 == afterDel1) {
            ic.deleteSurroundingText(1, 0)
        }

        assertTrue("KEYCODE_DEL must immediately emit imm.updateSelection echo", gotSelectionEcho)
        assertEquals(
            listOf(expectedAfterVoice - 1, expectedAfterVoice - 1, -1, -1),
            selectionUpdates.last()
        )
        assertEquals(
            "Buffer text before cursor must visibly shrink on KEYCODE_DEL",
            expectedAfterVoice - 1,
            afterDel1.length
        )
        assertEquals(
            "First backspace after voice input MUST emit exactly 1 remote backspace (not 2)",
            listOf(1),
            backspaces
        )

        // 3. Sustained 40 consecutive KEYCODE_DEL taps (crossing sentinel refill boundary!)
        //    must NEVER look empty, must ALWAYS emit a changed selection echo, and must emit
        //    exactly 1 remote backspace per tap.
        for (tap in 2..40) {
            val prevBefore = ic.getTextBeforeCursor(1024, 0)?.toString().orEmpty()
            assertTrue("Sentinel buffer must never become empty (tap=$tap)", prevBefore.isNotEmpty())
            val prevSel = selectionUpdates.last()[0]
            val prevCount = selectionUpdates.size

            assertTrue(ic.sendKeyEvent(down1))
            assertTrue(ic.sendKeyEvent(up1))

            assertTrue("Tap #$tap must emit changed selection echo", selectionUpdates.size > prevCount)
            val newSel = selectionUpdates.last()[0]
            assertTrue("Tap #$tap selection must change (prev=$prevSel, new=$newSel)", newSel != prevSel)
            val afterTap = ic.getTextBeforeCursor(1024, 0)?.toString().orEmpty()
            assertTrue("Buffer text must change on tap #$tap", afterTap != prevBefore)
        }
        assertEquals(40, backspaces.size)
        assertTrue(backspaces.all { it == 1 })
    }

    @Test
    fun velaImeProxyViewComposingBatchEditFocusLossAndDeleteSurroundingPreserveAllInvariants() {
        val committed = mutableListOf<String>()
        val backspaces = mutableListOf<Int>()
        val composing = mutableListOf<String>()
        val selectionUpdates = mutableListOf<List<Int>>()

        val imeView = VelaImeProxyView(
            context = app,
            onComposingChanged = { composing.add(it) },
            onCommitText = { committed.add(it) },
            onBackspace = { backspaces.add(it) },
            onEnter = {}
        ).apply {
            selectionUpdateObserverForTest = { s, e, cs, ce ->
                selectionUpdates.add(listOf(s, e, cs, ce))
            }
        }

        val attrs = EditorInfo()
        val ic = imeView.onCreateInputConnection(attrs)
        val base = attrs.initialSelStart

        // Batch edit defers updateSelection until outermost endBatchEdit (matching real TextView)
        assertTrue(ic.beginBatchEdit())
        assertTrue(ic.beginBatchEdit())
        assertTrue(ic.setComposingText("nihao", 1))
        assertEquals("Should defer updateSelection inside nested batch edit", 0, selectionUpdates.size)
        assertTrue("Inner endBatchEdit returns true while outer batch remains active", ic.endBatchEdit())
        assertEquals("Should still defer until outer batch ends", 0, selectionUpdates.size)
        assertFalse("Outermost endBatchEdit returns false when batch finishes", ic.endBatchEdit())
        assertEquals(listOf(listOf(base + 5, base + 5, base, base + 5)), selectionUpdates)

        // Updating composing to "niha" shrinks composing span cleanly with zero remote backspace
        assertTrue(ic.setComposingText("niha", 1))
        assertTrue(backspaces.isEmpty())
        assertEquals(listOf(base + 4, base + 4, base, base + 4), selectionUpdates.last())

        // AOSP BaseInputConnection.deleteSurroundingText excludes composing text (shifts span left)
        assertTrue(ic.deleteSurroundingText(1, 0))
        assertTrue(backspaces.isEmpty())
        assertEquals(listOf(base + 3, base + 3, base - 1, base + 3), selectionUpdates.last())

        // Focus loss discards raw uncommitted Pinyin without committing to remote host
        imeView.discardUncommittedComposing()
        assertTrue("Uncommitted Pinyin must NOT leak on focus loss", committed.isEmpty())
        assertEquals(listOf(base - 1, base - 1, -1, -1), selectionUpdates.last())

        // Subsequent commit + deleteSurroundingTextInCodePoints (WeType/Gboard Emoji path)
        assertTrue(ic.commitText("你好👋", 1))
        assertEquals(listOf("你好👋"), committed)
        assertEquals(listOf(base + 3, base + 3, -1, -1), selectionUpdates.last())

        assertTrue(ic.deleteSurroundingTextInCodePoints(1, 0))
        assertEquals(listOf(1), backspaces)
        assertEquals(listOf(base + 2, base + 2, -1, -1), selectionUpdates.last())
    }

    // =========================================================================
    // 6. Real AndroidManifest Tablet Orientation & ConfigChanges Boundary
    // =========================================================================

    @Test
    fun manifestProtectsSessionAndMainActivitiesFromRotationRecreationAndAllowsApi36Orientation() {
        val pm = app.packageManager
        val requiredConfigBits =
            ActivityInfo.CONFIG_ORIENTATION or
                ActivityInfo.CONFIG_SCREEN_SIZE or
                ActivityInfo.CONFIG_SCREEN_LAYOUT or
                ActivityInfo.CONFIG_SMALLEST_SCREEN_SIZE or
                ActivityInfo.CONFIG_KEYBOARD or
                ActivityInfo.CONFIG_KEYBOARD_HIDDEN or
                ActivityInfo.CONFIG_NAVIGATION or
                ActivityInfo.CONFIG_DENSITY or
                ActivityInfo.CONFIG_UI_MODE or
                ActivityInfo.CONFIG_COLOR_MODE or
                ActivityInfo.CONFIG_FONT_SCALE or
                ActivityInfo.CONFIG_LAYOUT_DIRECTION or
                ActivityInfo.CONFIG_TOUCHSCREEN

        for (cls in listOf(MainActivity::class.java, SessionActivity::class.java)) {
            val info = pm.getActivityInfo(ComponentName(app, cls), PackageManager.GET_META_DATA)
            assertEquals(
                "${cls.simpleName} must default to SCREEN_ORIENTATION_FULL_USER",
                ActivityInfo.SCREEN_ORIENTATION_FULL_USER,
                info.screenOrientation
            )
            assertEquals(
                "${cls.simpleName} must handle all tablet rotation/gamut/keyboard configChanges without recreate",
                requiredConfigBits,
                info.configChanges and requiredConfigBits
            )
        }

        // Verify AAPT2-compiled binary AndroidManifest.xml preserves Android 16 large-screen
        // orientation opt-out property on SessionActivity (Robolectric ShadowPackageManager
        // does not populate getProperty() on API 34, so read the compiled binary manifest directly).
        val androidNs = "http://schemas.android.com/apk/res/android"
        var insideSessionActivity = false
        var foundRestrictedResizabilityProperty = false
        app.assets.openXmlResourceParser("AndroidManifest.xml").use { parser ->
            var event = parser.eventType
            while (event != org.xmlpull.v1.XmlPullParser.END_DOCUMENT) {
                when (event) {
                    org.xmlpull.v1.XmlPullParser.START_TAG -> {
                        if (parser.name == "activity") {
                            val actName = parser.getAttributeValue(androidNs, "name").orEmpty()
                            insideSessionActivity = actName.endsWith(".SessionActivity") || actName == "app.vela.android.SessionActivity"
                        } else if (insideSessionActivity && parser.name == "property") {
                            val propName = parser.getAttributeValue(androidNs, "name")
                            val propVal = parser.getAttributeBooleanValue(androidNs, "value", false)
                            if (propName == "android.window.PROPERTY_COMPAT_ALLOW_RESTRICTED_RESIZABILITY" && propVal) {
                                foundRestrictedResizabilityProperty = true
                            }
                        }
                    }
                    org.xmlpull.v1.XmlPullParser.END_TAG -> {
                        if (parser.name == "activity") {
                            insideSessionActivity = false
                        }
                    }
                }
                event = parser.next()
            }
        }
        assertTrue(
            "Compiled AndroidManifest.xml must declare PROPERTY_COMPAT_ALLOW_RESTRICTED_RESIZABILITY=true on SessionActivity",
            foundRestrictedResizabilityProperty
        )

        // Real Android Configuration object for Galaxy Tab S9 Ultra rotating to portrait
        val tabletPortraitCfg = Configuration().apply {
            orientation = Configuration.ORIENTATION_PORTRAIT
            screenWidthDp = 924
            screenHeightDp = 1480
        }
        val portraitNow = SessionOrientationGeometry.resolveConfigPortrait(
            screenWidthDp = tabletPortraitCfg.screenWidthDp,
            screenHeightDp = tabletPortraitCfg.screenHeightDp,
            configOrientation = tabletPortraitCfg.orientation
        )
        assertTrue(portraitNow)
        val reconciler = OrientationLayoutReconciler()
        assertTrue(
            reconciler.onConfigurationChanged(
                portraitNow = portraitNow,
                configWidthDp = tabletPortraitCfg.screenWidthDp,
                configHeightDp = tabletPortraitCfg.screenHeightDp,
                density = 2.0f,
                currentRootWidthPx = 2960,
                currentRootHeightPx = 1848
            )
        )
        assertEquals(ContainerLayoutDisposition.STALE_PRE_LAYOUT, reconciler.onContainerLayout(2960, 1848))
        assertEquals(ContainerLayoutDisposition.SETTLED, reconciler.onContainerLayout(1848, 2960))
    }

    @Test
    @Config(sdk = [Build.VERSION_CODES.P])
    fun sessionActivityInstantiatesWithoutApi29ClassVerificationErrorsOnAndroid9() {
        val clazz = SessionActivity::class.java
        val declaredFieldTypeNames = clazz.declaredFields.map { it.type.name }
        assertFalse(
            "SessionActivity must never declare an API 29+ PowerManager.OnThermalStatusChangedListener field directly (causes NoClassDefFoundError on Android 9 TV boxes)",
            declaredFieldTypeNames.any { it.contains("OnThermalStatusChangedListener") }
        )
        val instance = clazz.getDeclaredConstructor().newInstance()
        assertNotNull(instance)
    }

    @Test
    fun manifestDeclaresApi28MinSdkNonBreakingTvFeaturesAndLeanbackBanner() {
        assertEquals(Build.VERSION_CODES.P, app.applicationInfo.minSdkVersion)

        val androidNs = "http://schemas.android.com/apk/res/android"
        val optionalFeatures = mutableMapOf<String, Boolean>()
        var hasLeanbackLauncher = false
        var hasApplicationBanner = false
        app.assets.openXmlResourceParser("AndroidManifest.xml").use { parser ->
            var event = parser.eventType
            while (event != org.xmlpull.v1.XmlPullParser.END_DOCUMENT) {
                if (event == org.xmlpull.v1.XmlPullParser.START_TAG) {
                    when (parser.name) {
                        "application" -> {
                            hasApplicationBanner =
                                parser.getAttributeResourceValue(androidNs, "banner", 0) != 0 ||
                                !parser.getAttributeValue(androidNs, "banner").isNullOrBlank()
                        }
                        "uses-feature" -> {
                            val name = parser.getAttributeValue(androidNs, "name")
                            if (name != null) {
                                optionalFeatures[name] = parser.getAttributeBooleanValue(androidNs, "required", true)
                            }
                        }
                        "category" -> {
                            if (parser.getAttributeValue(androidNs, "name") == "android.intent.category.LEANBACK_LAUNCHER") {
                                hasLeanbackLauncher = true
                            }
                        }
                    }
                }
                event = parser.next()
            }
        }

        assertEquals(false, optionalFeatures["android.hardware.camera"])
        assertEquals(false, optionalFeatures["android.hardware.touchscreen"])
        assertEquals(false, optionalFeatures["android.hardware.microphone"])
        assertEquals(false, optionalFeatures["android.hardware.wifi"])
        assertEquals(false, optionalFeatures["android.software.leanback"])
        assertTrue(
            "LEANBACK_LAUNCHER must be declared now that Android TV D-pad focus UX has landed",
            hasLeanbackLauncher
        )
        assertTrue(
            "android:banner must be declared on <application> for Android TV Leanback launcher",
            hasApplicationBanner
        )
    }

    @Test
    fun realBatchedCapturedMouseMotionEventAndRemoteCursorOverlayHiddenSuppression() {
        // 1. Real Android MotionEvent with 4 historical relative samples + 1 current sample (500Hz mouse batch)
        val ev = MotionEvent.obtain(1000L, 1000L, MotionEvent.ACTION_MOVE, 2.5f, -1.0f, 0)
        ev.source = InputDevice.SOURCE_MOUSE_RELATIVE
        ev.addBatch(1002L, 4.0f, 0.5f, 0f, 0f, 0)
        ev.addBatch(1004L, -1.5f, 3.0f, 0f, 0f, 0)
        ev.addBatch(1006L, 6.0f, -2.5f, 0f, 0f, 0)
        ev.addBatch(1008L, 3.0f, 1.5f, 0f, 0f, 0)
        try {
            assertEquals(4, ev.historySize)
            val (sumDx, sumDy) = HardwareInputMapper.sumCapturedPointerRelativeDelta(ev)
            // 2.5 + 4.0 - 1.5 + 6.0 + 3.0 = 14.0; -1.0 + 0.5 + 3.0 - 2.5 + 1.5 = 1.5
            assertEquals(14.0f, sumDx, 1e-5f)
            assertEquals(1.5f, sumDy, 1e-5f)
        } finally {
            ev.recycle()
        }

        // 2. Real RemoteCursorOverlayView stays hidden when host sent visible = false OR relativeMouseForced = true
        val overlay = RemoteCursorOverlayView(app)
        assertFalse(overlay.isCursorVisible)

        // Pre-host-update local motion shows fallback arrow immediately
        overlay.applyLocalDelta(0.05f, 0.05f, inputSeq = 1)
        assertTrue(overlay.isCursorVisible)

        // Host hides OS cursor (3D game / GTA) with matching causal inputEchoSeq = 1 -> hides immediately
        overlay.updateFromHost(
            visible = false,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.5f,
            yNorm = 0.5f,
            shapeHash = 0L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 1
        )
        assertFalse("Host visible=false must hide cursor overlay", overlay.isCursorVisible)

        // Subsequent local deltas while host cursor is hidden MUST NOT flash ghost cursor!
        overlay.applyLocalDelta(0.10f, -0.05f, inputSeq = 2)
        assertFalse("applyLocalDelta must NOT un-hide cursor while host cursor is hidden", overlay.isCursorVisible)

        // Host returns to 2D desktop (visible = true) -> cursor becomes visible again
        overlay.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.5f,
            yNorm = 0.5f,
            shapeHash = 0L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 2
        )
        assertTrue(overlay.isCursorVisible)

        // Manual Relative Mouse (FPS) override hides cursor immediately and suppresses applyLocalDelta + host echoes
        overlay.setRelativeMouseForced(true)
        assertFalse(overlay.isCursorVisible)
        overlay.applyLocalDelta(0.08f, 0.04f, inputSeq = 3)
        assertFalse("applyLocalDelta must stay hidden when relativeMouseForced=true", overlay.isCursorVisible)
        overlay.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.6f,
            yNorm = 0.6f,
            shapeHash = 0L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 3
        )
        assertFalse("Host visible=true echo must stay suppressed when relativeMouseForced=true", overlay.isCursorVisible)

        // Turning off manual override restores latest authoritative host visibility
        overlay.setRelativeMouseForced(false)
        assertTrue(overlay.isCursorVisible)
    }

    companion object {
        private fun obtainMultiTouchEvent(
            downTime: Long,
            eventTime: Long,
            actionMasked: Int,
            actionIndex: Int = 0,
            pointers: List<Triple<Int, Float, Float>>,
            flags: Int = 0,
            toolType: Int = MotionEvent.TOOL_TYPE_FINGER
        ): MotionEvent {
            val count = pointers.size
            val props = Array(count) { i ->
                MotionEvent.PointerProperties().apply {
                    id = pointers[i].first
                    this.toolType = toolType
                }
            }
            val coords = Array(count) { i ->
                MotionEvent.PointerCoords().apply {
                    x = pointers[i].second
                    y = pointers[i].third
                    pressure = 1.0f
                    size = 1.0f
                }
            }
            val encodedAction = when (actionMasked) {
                MotionEvent.ACTION_POINTER_DOWN,
                MotionEvent.ACTION_POINTER_UP ->
                    actionMasked or (actionIndex shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
                else -> actionMasked
            }
            return MotionEvent.obtain(
                downTime,
                eventTime,
                encodedAction,
                count,
                props,
                coords,
                0,
                0,
                1f,
                1f,
                0,
                0,
                InputDevice.SOURCE_TOUCHSCREEN,
                flags
            )
        }
    }
}
