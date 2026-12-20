package app.vela.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.hypot

class VirtualGamepadStateTest {

    @Test
    fun `canonical button bitmasks match core vela-protocol 1 to 1`() {
        assertEquals(0x0001, VirtualGamepadButtons.DPAD_UP)
        assertEquals(0x0002, VirtualGamepadButtons.DPAD_DOWN)
        assertEquals(0x0004, VirtualGamepadButtons.DPAD_LEFT)
        assertEquals(0x0008, VirtualGamepadButtons.DPAD_RIGHT)
        assertEquals(0x0010, VirtualGamepadButtons.START)
        assertEquals(0x0020, VirtualGamepadButtons.BACK)
        assertEquals(0x0040, VirtualGamepadButtons.LEFT_THUMB)
        assertEquals(0x0080, VirtualGamepadButtons.RIGHT_THUMB)
        assertEquals(0x0100, VirtualGamepadButtons.LEFT_SHOULDER)
        assertEquals(0x0200, VirtualGamepadButtons.RIGHT_SHOULDER)
        assertEquals(0x0400, VirtualGamepadButtons.GUIDE)
        assertEquals(0x0800, VirtualGamepadButtons.TOUCHPAD)
        assertEquals(0x1000, VirtualGamepadButtons.SOUTH)
        assertEquals(0x2000, VirtualGamepadButtons.EAST)
        assertEquals(0x4000, VirtualGamepadButtons.WEST)
        assertEquals(0x8000, VirtualGamepadButtons.NORTH)
    }

    @Test
    fun `floating left stick maps UP to +1f DOWN to -1f respects deadzone and emits reliable neutral on up`() {
        val engine = VirtualGamepadStateEngine(deadzone = 0.08f)
        val radius = 100f

        // Touch down offset by (+20, +10) inside travel radius -> becomes floating anchor at (120, 110) with zero jump
        val downFrame = engine.onLeftStickDown(
            pointerId = 1L,
            x = 120f,
            y = 110f,
            zoneCenterX = 100f,
            zoneCenterY = 100f,
            travelRadiusPx = radius,
            nowMs = 1000L
        )
        assertNull(downFrame)

        // Small jitter inside 0.08f deadzone (6px / 100px = 0.06f) stays neutral
        val jitterFrame = engine.onLeftStickMove(1L, x = 120f, y = 104f, travelRadiusPx = radius, nowMs = 1016L)
        assertNull(jitterFrame)

        // Drag straight UP in screen coordinates (y decreases by 100px) -> ly = +1.0f
        val upDrag = engine.onLeftStickMove(1L, x = 120f, y = 10f, travelRadiusPx = radius, nowMs = 1032L)
        assertNotNull(upDrag)
        assertEquals(0f, upDrag!!.lx, 0.001f)
        assertEquals(1.0f, upDrag.ly, 0.001f)
        assertFalse(upDrag.reliableEdge)

        // Drag straight DOWN (y increases by 100px from anchor 110 -> 210) -> ly = -1.0f
        val downDrag = engine.onLeftStickMove(1L, x = 120f, y = 210f, travelRadiusPx = radius, nowMs = 1048L)
        assertNotNull(downDrag)
        assertEquals(0f, downDrag!!.lx, 0.001f)
        assertEquals(-1.0f, downDrag.ly, 0.001f)

        // Drag far diagonally -> circularly clamped to unit circle (hypot <= 1.0)
        val diagDrag = engine.onLeftStickMove(1L, x = 320f, y = -90f, travelRadiusPx = radius, nowMs = 1064L)
        assertNotNull(diagDrag)
        assertTrue(diagDrag!!.lx > 0.7f)
        assertTrue(diagDrag.ly > 0.7f)
        assertTrue(hypot(diagDrag.lx, diagDrag.ly) <= 1.001f)

        // Pointer UP snaps back to (0, 0) with reliableEdge = true
        val upFrame = engine.onLeftStickUp(1L, nowMs = 1080L)
        assertNotNull(upFrame)
        assertEquals(0f, upFrame!!.lx, 0.0001f)
        assertEquals(0f, upFrame.ly, 0.0001f)
        assertTrue(upFrame.reliableEdge)
        assertTrue(upFrame.isNeutral())
    }

    @Test
    fun `left stick double tap engages LEFT_THUMB while held and releases cleanly on up`() {
        val engine = VirtualGamepadStateEngine()

        // First quick tap
        assertNull(engine.onLeftStickDown(10L, 100f, 100f, 100f, 100f, 100f, nowMs = 1000L))
        assertNull(engine.onLeftStickUp(10L, nowMs = 1080L))

        // Second tap within double-tap window engages LEFT_THUMB
        val secondDown = engine.onLeftStickDown(11L, 100f, 100f, 100f, 100f, 100f, nowMs = 1220L)
        assertNotNull(secondDown)
        assertEquals(VirtualGamepadButtons.LEFT_THUMB, secondDown!!.buttons)
        assertTrue(secondDown.reliableEdge)

        // Dragging while double-tap sprinting keeps LEFT_THUMB held
        val sprintForward = engine.onLeftStickMove(11L, 100f, 0f, 100f, nowMs = 1260L)
        assertNotNull(sprintForward)
        assertEquals(VirtualGamepadButtons.LEFT_THUMB, sprintForward!!.buttons)
        assertEquals(1.0f, sprintForward.ly, 0.001f)

        // Release clears both LEFT_THUMB and stick axis reliably
        val release = engine.onLeftStickUp(11L, nowMs = 1400L)
        assertNotNull(release)
        assertEquals(0, release!!.buttons)
        assertEquals(0f, release.ly, 0.0001f)
        assertTrue(release.reliableEdge)
    }

    @Test
    fun `four concurrent fingers drive RT left stick face button and swipe look with zero cross cancel`() {
        val engine = VirtualGamepadStateEngine()

        // Finger 1: hold RT (255)
        val f1 = engine.onTriggerDown(pointerId = 1L, isRight = true, value = 255)
        assertNotNull(f1)
        assertEquals(255, f1!!.rt)
        assertTrue(f1.reliableEdge)

        // Finger 2: left stick full right + slightly up
        engine.onLeftStickDown(pointerId = 2L, x = 100f, y = 100f, zoneCenterX = 100f, zoneCenterY = 100f, travelRadiusPx = 100f, nowMs = 2000L)
        val f2 = engine.onLeftStickMove(pointerId = 2L, x = 200f, y = 100f, travelRadiusPx = 100f, nowMs = 2016L)
        assertNotNull(f2)
        assertEquals(255, f2!!.rt)
        assertEquals(1.0f, f2.lx, 0.001f)

        // Finger 3: press SOUTH (A / ×)
        val f3 = engine.onButtonDown(pointerId = 3L, buttonMask = VirtualGamepadButtons.SOUTH)
        assertNotNull(f3)
        assertEquals(VirtualGamepadButtons.SOUTH, f3!!.buttons)
        assertEquals(255, f3.rt)
        assertEquals(1.0f, f3.lx, 0.001f)
        assertTrue(f3.reliableEdge)

        // Finger 4: swipe right camera right & up (explicitly in SWIPE_LOOK mode)
        engine.setRightZoneMode(VirtualRightZoneMode.SWIPE_LOOK)
        engine.onSwipeLookDown(pointerId = 4L, x = 500f, y = 300f, nowMs = 2020L)
        val f4 = engine.onSwipeLookMove(pointerId = 4L, x = 520f, y = 285f, nowMs = 2036L, lookSensitivity = 1.2f)
        assertNotNull(f4)
        assertEquals(4, engine.activePointerCount)
        assertEquals(255, f4!!.rt)
        assertEquals(1.0f, f4.lx, 0.001f)
        assertEquals(VirtualGamepadButtons.SOUTH, f4.buttons)
        assertTrue("Expected +rx when swiping right, got ${f4.rx}", f4.rx > 0.2f)
        assertTrue("Expected +ry when swiping up, got ${f4.ry}", f4.ry > 0.15f)

        // Release Finger 3 (SOUTH) -> RT, left stick, and swipe look remain completely intact
        val afterRelease3 = engine.onButtonUp(pointerId = 3L)
        assertNotNull(afterRelease3)
        assertEquals(0, afterRelease3!!.buttons)
        assertEquals(255, afterRelease3.rt)
        assertEquals(1.0f, afterRelease3.lx, 0.001f)
        assertTrue(afterRelease3.rx > 0.2f)
        assertEquals(3, engine.activePointerCount)

        // Release Finger 4 (swipe look) -> rx/ry zero reliably; RT & left stick untouched
        val afterRelease4 = engine.onSwipeLookUp(pointerId = 4L, nowMs = 2050L)
        assertNotNull(afterRelease4)
        assertEquals(0f, afterRelease4!!.rx, 0.0001f)
        assertEquals(0f, afterRelease4.ry, 0.0001f)
        assertTrue(afterRelease4.reliableEdge)
        assertEquals(255, afterRelease4.rt)
        assertEquals(1.0f, afterRelease4.lx, 0.001f)

        // Release Finger 1 (RT) -> left stick still held
        val afterRelease1 = engine.onTriggerUp(pointerId = 1L, isRight = true)
        assertNotNull(afterRelease1)
        assertEquals(0, afterRelease1!!.rt)
        assertEquals(1.0f, afterRelease1.lx, 0.001f)
        assertEquals(1, engine.activePointerCount)
    }

    @Test
    fun `dpad supports all 8 directions and continuous single-finger slide`() {
        assertEquals(0, computeDpadMask(2f, -2f, deadzonePx = 10f))
        assertEquals(VirtualGamepadButtons.DPAD_RIGHT, computeDpadMask(40f, 0f, 10f))
        assertEquals(
            VirtualGamepadButtons.DPAD_DOWN or VirtualGamepadButtons.DPAD_RIGHT,
            computeDpadMask(30f, 30f, 10f)
        )
        assertEquals(VirtualGamepadButtons.DPAD_DOWN, computeDpadMask(0f, 40f, 10f))
        assertEquals(
            VirtualGamepadButtons.DPAD_DOWN or VirtualGamepadButtons.DPAD_LEFT,
            computeDpadMask(-30f, 30f, 10f)
        )
        assertEquals(VirtualGamepadButtons.DPAD_LEFT, computeDpadMask(-40f, 0f, 10f))
        assertEquals(
            VirtualGamepadButtons.DPAD_UP or VirtualGamepadButtons.DPAD_LEFT,
            computeDpadMask(-30f, -30f, 10f)
        )
        assertEquals(VirtualGamepadButtons.DPAD_UP, computeDpadMask(0f, -40f, 10f))
        assertEquals(
            VirtualGamepadButtons.DPAD_UP or VirtualGamepadButtons.DPAD_RIGHT,
            computeDpadMask(30f, -30f, 10f)
        )

        val engine = VirtualGamepadStateEngine()
        val up = engine.onDpadDown(pointerId = 5L, dx = 0f, dy = -40f, deadzonePx = 10f)
        assertEquals(VirtualGamepadButtons.DPAD_UP, up!!.buttons)
        assertTrue(up.reliableEdge)

        val upRight = engine.onDpadMove(pointerId = 5L, dx = 35f, dy = -35f, deadzonePx = 10f)
        assertEquals(VirtualGamepadButtons.DPAD_UP or VirtualGamepadButtons.DPAD_RIGHT, upRight!!.buttons)
        assertTrue(upRight.reliableEdge)

        // Staying in same sector emits null (no redundant churn)
        assertNull(engine.onDpadMove(pointerId = 5L, dx = 36f, dy = -34f, deadzonePx = 10f))

        val right = engine.onDpadMove(pointerId = 5L, dx = 40f, dy = 0f, deadzonePx = 10f)
        assertEquals(VirtualGamepadButtons.DPAD_RIGHT, right!!.buttons)

        val release = engine.onDpadUp(pointerId = 5L)
        assertEquals(0, release!!.buttons)
        assertTrue(release.reliableEdge)
    }

    @Test
    fun `swipe look scales with sensitivity and decays cleanly to zero on idle tick`() {
        val lowSensEngine = VirtualGamepadStateEngine().apply {
            setRightZoneMode(VirtualRightZoneMode.SWIPE_LOOK)
        }
        lowSensEngine.onSwipeLookDown(1L, 100f, 100f, nowMs = 1000L)
        val lowFrame = lowSensEngine.onSwipeLookMove(1L, 108f, 100f, nowMs = 1016L, lookSensitivity = 0.6f)

        val highSensEngine = VirtualGamepadStateEngine().apply {
            setRightZoneMode(VirtualRightZoneMode.SWIPE_LOOK)
        }
        highSensEngine.onSwipeLookDown(1L, 100f, 100f, nowMs = 1000L)
        val highFrame = highSensEngine.onSwipeLookMove(1L, 108f, 100f, nowMs = 1016L, lookSensitivity = 1.8f)

        assertNotNull(lowFrame)
        assertNotNull(highFrame)
        assertTrue("Higher sensitivity should deflect further", highFrame!!.rx > lowFrame!!.rx * 2.0f)

        // Finger pauses on screen -> idle ticks smoothly decay rx back to 0f and finish with reliableEdge = true
        var now = 1016L
        var lastDecayed: VirtualGamepadFrame? = highFrame
        var reachedZeroReliable = false
        for (step in 1..40) {
            now += 16L
            val tickFrame = highSensEngine.onTick(now)
            if (tickFrame != null) {
                assertTrue(tickFrame.rx <= lastDecayed!!.rx + 0.0001f)
                lastDecayed = tickFrame
                if (tickFrame.rx == 0f && tickFrame.ry == 0f && tickFrame.reliableEdge) {
                    reachedZeroReliable = true
                    break
                }
            }
        }
        assertTrue("Expected SWIPE_LOOK to decay cleanly to 0f with reliableEdge = true", reachedZeroReliable)
        assertFalse(highSensEngine.hasPendingSwipeDecay())
    }

    @Test
    fun `twin stick mode drives floating right thumbstick and resets cleanly on mode switch`() {
        val engine = VirtualGamepadStateEngine()
        assertNull(engine.setRightZoneMode(VirtualRightZoneMode.TWIN_STICK))

        // Swipe look calls are ignored in TWIN_STICK mode
        assertNull(engine.onSwipeLookDown(9L, 500f, 300f, nowMs = 100L))
        assertNull(engine.onSwipeLookMove(9L, 560f, 250f, nowMs = 116L))

        // Right stick UP -> ry = +1.0f
        assertNull(engine.onRightStickDown(2L, 600f, 300f, 600f, 300f, 80f, nowMs = 200L))
        val aimUp = engine.onRightStickMove(2L, 600f, 220f, 80f, nowMs = 216L)
        assertNotNull(aimUp)
        assertEquals(0f, aimUp!!.rx, 0.001f)
        assertEquals(1.0f, aimUp.ry, 0.001f)

        // Switching back to SWIPE_LOOK clears active right stick with reliableEdge = true
        val switched = engine.setRightZoneMode(VirtualRightZoneMode.SWIPE_LOOK)
        assertNotNull(switched)
        assertEquals(0f, switched!!.rx, 0.0001f)
        assertEquals(0f, switched.ry, 0.0001f)
        assertTrue(switched.reliableEdge)
    }

    @Test
    fun `RT throttle lock overrides trigger until toggled off or resetAll`() {
        val engine = VirtualGamepadStateEngine()

        // Lock RT on
        val locked = engine.toggleThrottleLock()
        assertTrue(engine.isThrottleLocked)
        assertEquals(255, locked.rt)
        assertTrue(locked.reliableEdge)

        // Manual RT press & release while locked keeps rt = 255
        assertNull(engine.onTriggerDown(pointerId = 3L, isRight = true, value = 255))
        assertNull(engine.onTriggerUp(pointerId = 3L, isRight = true))
        assertEquals(255, engine.currentFrame.rt)

        // Toggle off restores rt = 0 reliably
        val unlocked = engine.toggleThrottleLock()
        assertFalse(engine.isThrottleLocked)
        assertEquals(0, unlocked.rt)
        assertTrue(unlocked.reliableEdge)
    }

    @Test
    fun `resetAll clears all active inputs and emits neutral reliable frame only when active`() {
        val engine = VirtualGamepadStateEngine()

        // Already idle -> returns null
        assertNull(engine.resetAll())

        // Activate multiple inputs + throttle lock
        engine.setRightZoneMode(VirtualRightZoneMode.SWIPE_LOOK)
        engine.toggleThrottleLock()
        engine.onLeftStickDown(1L, 100f, 100f, 100f, 100f, 100f, nowMs = 100L)
        engine.onLeftStickMove(1L, 200f, 0f, 100f, nowMs = 116L)
        engine.onButtonDown(2L, VirtualGamepadButtons.NORTH)
        engine.onTriggerDown(3L, isRight = false, value = 255)
        engine.onSwipeLookDown(4L, 400f, 200f, nowMs = 100L)
        engine.onSwipeLookMove(4L, 440f, 180f, nowMs = 116L)

        val reset = engine.resetAll()
        assertNotNull(reset)
        assertTrue(reset!!.isNeutral())
        assertTrue(reset.reliableEdge)
        assertFalse(engine.isThrottleLocked)
        assertEquals(0, engine.activePointerCount)

        // Second reset when already neutral returns null
        assertNull(engine.resetAll())
    }

    @Test
    fun `onPointerCancelOrUp releases cancelled pointer without affecting sibling pointers`() {
        val engine = VirtualGamepadStateEngine()
        engine.onButtonDown(1L, VirtualGamepadButtons.WEST)
        engine.onTriggerDown(2L, isRight = false, value = 255)

        val afterCancel1 = engine.onPointerCancelOrUp(1L)
        assertNotNull(afterCancel1)
        assertEquals(0, afterCancel1!!.buttons)
        assertEquals(255, afterCancel1.lt)
        assertEquals(1, engine.activePointerCount)
    }

    @Test
    fun `applyVirtualGamepadResetToken clears RT LOCK and active touches synchronously in visualState`() {
        val engine = VirtualGamepadStateEngine().apply {
            setRightZoneMode(VirtualRightZoneMode.SWIPE_LOOK)
        }
        engine.toggleThrottleLock()
        engine.onLeftStickDown(1L, 100f, 100f, 100f, 100f, 100f, nowMs = 100L)
        engine.onLeftStickMove(1L, 200f, 0f, 100f, nowMs = 116L)
        engine.onButtonDown(2L, VirtualGamepadButtons.SOUTH)
        engine.onSwipeLookDown(3L, 400f, 200f, nowMs = 100L)
        engine.onSwipeLookMove(3L, 440f, 180f, nowMs = 116L)

        var visualState = engine.visualState()
        assertTrue(visualState.throttleLocked)
        assertEquals(255, visualState.rt)
        assertTrue(visualState.leftStickActive)
        assertTrue(visualState.swipeLookActive)
        assertEquals(VirtualGamepadButtons.SOUTH, visualState.pressedButtons)

        val emittedFrames = mutableListOf<VirtualGamepadFrame>()

        // Token 0 is initial no-op
        applyVirtualGamepadResetToken(
            resetToken = 0,
            engine = engine,
            onVisualStateUpdated = { visualState = it },
            onFrame = { emittedFrames.add(it) }
        )
        assertTrue(visualState.throttleLocked)
        assertTrue(emittedFrames.isEmpty())

        // Monotonic resetToken > 0 clears RT LOCK, sticks, buttons, and visualState synchronously
        // even if caller's onFrame drops packets while disconnected
        applyVirtualGamepadResetToken(
            resetToken = 1,
            engine = engine,
            onVisualStateUpdated = { visualState = it },
            onFrame = { emittedFrames.add(it) }
        )
        assertFalse(engine.isThrottleLocked)
        assertEquals(0, engine.activePointerCount)
        assertFalse(visualState.throttleLocked)
        assertEquals(0, visualState.rt)
        assertEquals(0, visualState.lt)
        assertEquals(0, visualState.pressedButtons)
        assertFalse(visualState.leftStickActive)
        assertFalse(visualState.rightStickActive)
        assertFalse(visualState.swipeLookActive)
        assertEquals(1, emittedFrames.size)
        assertTrue(emittedFrames[0].isNeutral())
        assertTrue(emittedFrames[0].reliableEdge)

        // Subsequent resetToken when already clean keeps visualState neutral without redundant wire frames
        applyVirtualGamepadResetToken(
            resetToken = 2,
            engine = engine,
            onVisualStateUpdated = { visualState = it },
            onFrame = { emittedFrames.add(it) }
        )
        assertFalse(visualState.throttleLocked)
        assertEquals(1, emittedFrames.size)
    }

    @Test
    fun `stale dpad pointer move after resetAll does not re-engage buttons until fresh press`() {
        val engine = VirtualGamepadStateEngine()
        val down = engine.onDpadDown(pointerId = 5L, dx = 0f, dy = -40f, deadzonePx = 10f)
        assertEquals(VirtualGamepadButtons.DPAD_UP, down!!.buttons)

        val reset = engine.resetAll()
        assertNotNull(reset)
        assertTrue(reset!!.isNeutral())
        assertEquals(0, engine.activePointerCount)

        // Residual move from pre-reset finger must be ignored
        assertNull(engine.onDpadMove(pointerId = 5L, dx = 40f, dy = 0f, deadzonePx = 10f))
        assertTrue(engine.currentFrame.isNeutral())

        // Fresh press works again cleanly
        val fresh = engine.onDpadDown(pointerId = 5L, dx = 40f, dy = 0f, deadzonePx = 10f)
        assertEquals(VirtualGamepadButtons.DPAD_RIGHT, fresh!!.buttons)
    }

    @Test
    fun `engine defaults to TWIN_STICK and holds continuous right stick deflection without idle decay`() {
        val engine = VirtualGamepadStateEngine(deadzone = 0.08f)
        assertEquals(VirtualRightZoneMode.TWIN_STICK, engine.currentRightZoneMode)

        assertNull(engine.onRightStickDown(1L, 600f, 300f, 600f, 300f, 100f, nowMs = 1000L))
        val moved = engine.onRightStickMove(1L, 700f, 300f, 100f, nowMs = 1016L)
        assertNotNull(moved)
        assertEquals(1.0f, moved!!.rx, 0.001f)
        assertEquals(0f, moved.ry, 0.001f)

        // Unlike SWIPE_LOOK, holding thumb still in TWIN_STICK does NOT decay after 32ms
        assertNull(engine.onTick(1050L))
        assertNull(engine.onTick(1500L))
        assertEquals(1.0f, engine.currentFrame.rx, 0.001f)
    }

    @Test
    fun `floating stick visual center tracks physics anchor 1 to 1`() {
        val engine = VirtualGamepadStateEngine()
        val zoneX = 200f
        val zoneY = 200f
        val radius = 100f

        engine.onRightStickDown(1L, x = 240f, y = 170f, zoneCenterX = zoneX, zoneCenterY = zoneY, travelRadiusPx = radius, nowMs = 1000L)
        val visual = engine.visualState()
        assertEquals(40f, visual.rightAnchorShiftX, 0.001f)
        assertEquals(-30f, visual.rightAnchorShiftY, 0.001f)

        val (activeCx, activeCy) = computeThumbstickVisualBaseCenter(
            centerX = zoneX,
            centerY = zoneY,
            isActive = visual.rightStickActive,
            anchorShiftX = visual.rightAnchorShiftX,
            anchorShiftY = visual.rightAnchorShiftY
        )
        assertEquals(240f, activeCx, 0.001f)
        assertEquals(170f, activeCy, 0.001f)

        val (idleCx, idleCy) = computeThumbstickVisualBaseCenter(
            centerX = zoneX,
            centerY = zoneY,
            isActive = false,
            anchorShiftX = visual.rightAnchorShiftX,
            anchorShiftY = visual.rightAnchorShiftY
        )
        assertEquals(zoneX, idleCx, 0.001f)
        assertEquals(zoneY, idleCy, 0.001f)
    }

    @Test
    fun `setStickDeadzone updates left and right stick deadzone dynamically`() {
        val engine = VirtualGamepadStateEngine(deadzone = 0.05f)
        assertEquals(0.05f, engine.currentStickDeadzone, 0.0001f)

        // With 0.05f deadzone, a 0.12f tilt emits non-zero output
        engine.onLeftStickDown(1L, 100f, 100f, 100f, 100f, 100f, nowMs = 100L)
        val smallTilt = engine.onLeftStickMove(1L, 112f, 100f, 100f, nowMs = 116L)
        assertNotNull(smallTilt)
        assertTrue(smallTilt!!.lx > 0f)

        // Raising deadzone to 0.15f suppresses the same 0.12f tilt reliably to neutral
        engine.setStickDeadzone(0.15f)
        assertEquals(0.15f, engine.currentStickDeadzone, 0.0001f)
        val suppressed = engine.onLeftStickMove(1L, 112f, 100f, 100f, nowMs = 132L)
        assertNotNull(suppressed)
        assertEquals(0f, suppressed!!.lx, 0.0001f)
        assertTrue(suppressed.reliableEdge)
        engine.onLeftStickUp(1L, nowMs = 148L)

        // Right stick also respects updated 0.15f deadzone
        engine.onRightStickDown(2L, 500f, 300f, 500f, 300f, 100f, nowMs = 200L)
        assertNull(engine.onRightStickMove(2L, 512f, 300f, 100f, nowMs = 216L))
        val beyondDeadzone = engine.onRightStickMove(2L, 540f, 300f, 100f, nowMs = 232L)
        assertNotNull(beyondDeadzone)
        assertTrue(beyondDeadzone!!.rx > 0f)
    }

    @Test
    fun `right stick applies precision response curve and look sensitivity scaling`() {
        val linear = applyRightStickCurve(rescaled = 0.5f, sensitivity = 1.0f, exponent = 1.0f)
        val precision = applyRightStickCurve(rescaled = 0.5f, sensitivity = 1.0f, exponent = VirtualGamepadStateEngine.DEFAULT_RIGHT_STICK_RESPONSE_EXPONENT)
        assertEquals(0.5f, linear, 0.001f)
        assertTrue("Precision curve should soften mid-range aim ($precision < $linear)", precision < linear)
        assertEquals(1.0f, applyRightStickCurve(rescaled = 1.0f, sensitivity = 1.0f), 0.001f)

        val engine = VirtualGamepadStateEngine(deadzone = 0.08f)
        engine.onRightStickDown(1L, 500f, 300f, 500f, 300f, 100f, nowMs = 100L)

        engine.setRightStickLookSensitivity(0.5f)
        val slow = engine.onRightStickMove(1L, 554f, 300f, 100f, nowMs = 116L)
        engine.setRightStickLookSensitivity(1.5f)
        val fast = engine.onRightStickMove(1L, 554f, 300f, 100f, nowMs = 132L)
        assertNotNull(slow)
        assertNotNull(fast)
        assertTrue("Higher look sensitivity should produce faster right-stick aim (${fast!!.rx} > ${slow!!.rx})", fast.rx > slow.rx * 2.5f)
        assertEquals(1.0f, applyRightStickCurve(rescaled = 1.0f, sensitivity = 2.0f), 0.001f)
    }

    @Test
    fun `edit mode previews exact configured opacity without 0_82 floor clamp`() {
        assertEquals(0.10f, resolveVirtualGamepadControlOpacity(0.10f, editMode = true), 0.0001f)
        assertEquals(0.35f, resolveVirtualGamepadControlOpacity(0.35f, editMode = true), 0.0001f)
        assertEquals(0.50f, resolveVirtualGamepadControlOpacity(0.50f, editMode = false), 0.0001f)
        assertEquals(1.00f, resolveVirtualGamepadControlOpacity(1.00f, editMode = true), 0.0001f)
        assertEquals(0.10f, resolveVirtualGamepadControlOpacity(0.01f, editMode = true), 0.0001f)
        assertEquals(1.00f, resolveVirtualGamepadControlOpacity(1.50f, editMode = true), 0.0001f)

        assertEquals(0.40f, stepVirtualGamepadOpacity(0.50f, -0.10f), 0.0001f)
        assertEquals(0.10f, stepVirtualGamepadOpacity(0.10f, -0.10f), 0.0001f)
        assertEquals(1.00f, stepVirtualGamepadOpacity(0.95f, +0.10f), 0.0001f)
    }

    @Test
    fun `top gamepad strip collapses dims and stays expanded in edit mode`() {
        val initial = resolveTopGamepadStripState(editMode = false, requestedExpanded = false, idleDimmed = false)
        assertFalse(initial.expanded)
        assertFalse(initial.dimmed)
        assertEquals(TOP_STRIP_ACTIVE_ALPHA, topGamepadStripAlpha(initial), 0.0001f)

        val afterDimTimeout = nextTopStripStateOnIdleTimeout(editMode = false, currentlyExpanded = false)
        assertFalse(afterDimTimeout.expanded)
        assertTrue(afterDimTimeout.dimmed)
        assertEquals(TOP_STRIP_IDLE_ALPHA, topGamepadStripAlpha(afterDimTimeout), 0.0001f)

        val expanded = resolveTopGamepadStripState(editMode = false, requestedExpanded = true, idleDimmed = true)
        assertTrue(expanded.expanded)
        assertFalse(expanded.dimmed)
        assertEquals(TOP_STRIP_ACTIVE_ALPHA, topGamepadStripAlpha(expanded), 0.0001f)

        val afterCollapseTimeout = nextTopStripStateOnIdleTimeout(editMode = false, currentlyExpanded = true)
        assertFalse(afterCollapseTimeout.expanded)
        assertFalse(afterCollapseTimeout.dimmed)

        val inEdit = resolveTopGamepadStripState(editMode = true, requestedExpanded = false, idleDimmed = true)
        assertTrue(inEdit.expanded)
        assertFalse(inEdit.dimmed)
        val editTimeout = nextTopStripStateOnIdleTimeout(editMode = true, currentlyExpanded = true)
        assertTrue(editTimeout.expanded)
        assertFalse(editTimeout.dimmed)
    }

    @Test
    fun `single pointer tracker releases stick reliably when pointer disappears or is consumed mid drag`() {
        val engine = VirtualGamepadStateEngine(deadzone = 0.08f)
        val tracker = VirtualSinglePointerTracker()
        val emitted = mutableListOf<VirtualGamepadFrame>()
        val radius = 100f

        fun step(changes: List<PointerSample>, nowMs: Long) {
            tracker.processChanges(
                changes = changes,
                onDown = { id, x, y ->
                    engine.onLeftStickDown(id, x, y, 100f, 100f, radius, nowMs)?.let(emitted::add)
                },
                onMove = { id, x, y ->
                    engine.onLeftStickMove(id, x, y, radius, nowMs)?.let(emitted::add)
                },
                onUp = { id ->
                    engine.onLeftStickUp(id, nowMs)?.let(emitted::add)
                }
            )
        }

        // 1. Touch down and drag full right -> lx = +1.0
        step(listOf(PointerSample(id = 1L, x = 100f, y = 100f, pressed = true)), 100L)
        step(listOf(PointerSample(id = 1L, x = 200f, y = 100f, pressed = true)), 116L)
        assertEquals(1L, tracker.activePointerId)
        assertEquals(1.0f, engine.currentFrame.lx, 0.001f)

        // 2. Active pointer disappears from event.changes (system gesture / ACTION_CANCEL drop) ->
        //    MUST immediately reset stick to (0, 0) with reliableEdge = true and clear activePointerId.
        step(emptyList(), 132L)
        assertNull(tracker.activePointerId)
        assertFalse(engine.visualState().leftStickActive)
        assertEquals(0f, engine.currentFrame.lx, 0.0001f)
        assertEquals(0f, engine.currentFrame.ly, 0.0001f)
        assertTrue(emitted.last().reliableEdge)

        // 3. Subsequent touch with a brand-new pointer ID works cleanly (not stuck ignoring new touches)
        step(listOf(PointerSample(id = 2L, x = 100f, y = 100f, pressed = true)), 160L)
        step(listOf(PointerSample(id = 2L, x = 0f, y = 100f, pressed = true)), 176L)
        assertEquals(2L, tracker.activePointerId)
        assertEquals(-1.0f, engine.currentFrame.lx, 0.001f)

        // 4. Parent/system interceptor consumes active pointer mid-drag -> immediately releases to neutral
        step(listOf(PointerSample(id = 2L, x = 0f, y = 100f, pressed = true, consumed = true)), 192L)
        assertNull(tracker.activePointerId)
        assertEquals(0f, engine.currentFrame.lx, 0.0001f)
        assertTrue(emitted.last().reliableEdge)
    }

    @Test
    fun `single pointer tracker cancelActive resets right stick to reliable neutral on coroutine cancellation`() {
        val engine = VirtualGamepadStateEngine(deadzone = 0.08f)
        val tracker = VirtualSinglePointerTracker()
        val emitted = mutableListOf<VirtualGamepadFrame>()
        val radius = 100f

        tracker.processChanges(
            changes = listOf(PointerSample(id = 7L, x = 100f, y = 100f, pressed = true)),
            onDown = { id, x, y ->
                engine.onRightStickDown(id, x, y, 100f, 100f, radius, 100L)?.let(emitted::add)
            },
            onMove = { _, _, _ -> },
            onUp = {}
        )
        tracker.processChanges(
            changes = listOf(PointerSample(id = 7L, x = 200f, y = 100f, pressed = true)),
            onDown = { _, _, _ -> },
            onMove = { id, x, y ->
                engine.onRightStickMove(id, x, y, radius, 116L)?.let(emitted::add)
            },
            onUp = {}
        )
        assertTrue(engine.visualState().rightStickActive)
        assertTrue(engine.currentFrame.rx > 0.5f)

        // Simulate pointerInput finally block on recomposition key change / editMode / dispose
        tracker.cancelActive { id ->
            engine.onRightStickUp(id, 132L)?.let(emitted::add)
        }
        assertNull(tracker.activePointerId)
        assertFalse(engine.visualState().rightStickActive)
        assertEquals(0f, engine.currentFrame.rx, 0.0001f)
        assertEquals(0f, engine.currentFrame.ry, 0.0001f)
        assertTrue(emitted.last().reliableEdge)
    }

    @Test
    fun `single pointer tracker multi touch ignores extra finger and ignores pre-consumed press`() {
        val tracker = VirtualSinglePointerTracker()
        val events = mutableListOf<String>()

        // Pre-consumed press must not be hijacked
        tracker.processChanges(
            changes = listOf(PointerSample(id = 10L, x = 50f, y = 50f, pressed = true, consumed = true)),
            onDown = { id, _, _ -> events.add("down:$id") },
            onMove = { id, _, _ -> events.add("move:$id") },
            onUp = { id -> events.add("up:$id") }
        )
        assertNull(tracker.activePointerId)
        assertTrue(events.isEmpty())

        // Finger 1 acquires stick; finger 2 pressing simultaneously does not steal
        tracker.processChanges(
            changes = listOf(PointerSample(id = 1L, x = 50f, y = 50f, pressed = true)),
            onDown = { id, _, _ -> events.add("down:$id") },
            onMove = { id, _, _ -> events.add("move:$id") },
            onUp = { id -> events.add("up:$id") }
        )
        tracker.processChanges(
            changes = listOf(
                PointerSample(id = 1L, x = 80f, y = 50f, pressed = true),
                PointerSample(id = 2L, x = 20f, y = 20f, pressed = true)
            ),
            onDown = { id, _, _ -> events.add("down:$id") },
            onMove = { id, _, _ -> events.add("move:$id") },
            onUp = { id -> events.add("up:$id") }
        )
        assertEquals(1L, tracker.activePointerId)

        // Finger 1 lifts while finger 2 stays pressed -> cleanly emits up:1 before acquiring down:2
        tracker.processChanges(
            changes = listOf(
                PointerSample(id = 1L, x = 80f, y = 50f, pressed = false),
                PointerSample(id = 2L, x = 25f, y = 25f, pressed = true)
            ),
            onDown = { id, _, _ -> events.add("down:$id") },
            onMove = { id, _, _ -> events.add("move:$id") },
            onUp = { id -> events.add("up:$id") }
        )
        assertEquals(2L, tracker.activePointerId)
        assertEquals(listOf("down:1", "move:1", "up:1", "down:2"), events)

        // Finger 2 lifts -> cleanly releases
        tracker.processChanges(
            changes = listOf(PointerSample(id = 2L, x = 25f, y = 25f, pressed = false)),
            onDown = { id, _, _ -> events.add("down:$id") },
            onMove = { id, _, _ -> events.add("move:$id") },
            onUp = { id -> events.add("up:$id") }
        )
        assertNull(tracker.activePointerId)
        assertEquals(listOf("down:1", "move:1", "up:1", "down:2", "up:2"), events)
    }

    @Test
    fun `multi pointer tracker releases disappearing pointers and cancelAll clears held buttons`() {
        val engine = VirtualGamepadStateEngine()
        val tracker = VirtualMultiPointerTracker()
        val emitted = mutableListOf<VirtualGamepadFrame>()

        fun process(changes: List<PointerSample>) {
            tracker.processChanges(
                changes = changes,
                onDown = { id, x, _ ->
                    val mask = if (x < 50f) VirtualGamepadButtons.SOUTH else VirtualGamepadButtons.EAST
                    engine.onButtonDown(id, mask)?.let(emitted::add)
                    true
                },
                onMove = { _, _, _ -> },
                onUp = { id -> engine.onButtonUp(id)?.let(emitted::add) }
            )
        }

        process(
            listOf(
                PointerSample(id = 1L, x = 20f, y = 50f, pressed = true),
                PointerSample(id = 2L, x = 80f, y = 50f, pressed = true)
            )
        )
        assertEquals(2, tracker.activeCount)
        assertEquals(VirtualGamepadButtons.SOUTH or VirtualGamepadButtons.EAST, engine.currentFrame.buttons)

        // Pointer 1 disappears without an explicit pressed=false change -> SOUTH released immediately
        process(listOf(PointerSample(id = 2L, x = 80f, y = 50f, pressed = true)))
        assertEquals(1, tracker.activeCount)
        assertEquals(VirtualGamepadButtons.EAST, engine.currentFrame.buttons)
        assertTrue(emitted.last().reliableEdge)

        // Coroutine cancellation releases remaining pointer 2 -> neutral reliable frame
        tracker.cancelAll { id -> engine.onButtonUp(id)?.let(emitted::add) }
        assertEquals(0, tracker.activeCount)
        assertEquals(0, engine.currentFrame.buttons)
        assertTrue(emitted.last().reliableEdge)
    }

    @Test
    fun `resetToken and dispose reset deflected twin sticks to reliable neutral`() {
        val engine = VirtualGamepadStateEngine()
        engine.onLeftStickDown(1L, 100f, 100f, 100f, 100f, 100f, 100L)
        engine.onLeftStickMove(1L, 200f, 100f, 100f, 116L)
        engine.onRightStickDown(2L, 500f, 300f, 500f, 300f, 100f, 100L)
        engine.onRightStickMove(2L, 600f, 300f, 100f, 116L)
        assertTrue(engine.visualState().leftStickActive)
        assertTrue(engine.visualState().rightStickActive)

        var lastVisual: VirtualGamepadVisualState? = null
        var lastFrame: VirtualGamepadFrame? = null
        applyVirtualGamepadResetToken(
            resetToken = 1,
            engine = engine,
            onVisualStateUpdated = { lastVisual = it },
            onFrame = { lastFrame = it }
        )
        assertNotNull(lastVisual)
        assertFalse(lastVisual!!.leftStickActive)
        assertFalse(lastVisual!!.rightStickActive)
        assertNotNull(lastFrame)
        assertTrue(lastFrame!!.isNeutral())
        assertTrue(lastFrame!!.reliableEdge)
    }
}
