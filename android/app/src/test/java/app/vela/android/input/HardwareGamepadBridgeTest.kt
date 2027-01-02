package app.vela.android.input

import android.view.InputDevice
import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.hypot

class HardwareGamepadBridgeTest {

    private fun dualSenseDescriptor(deviceId: Int = 10) = GamepadDeviceDescriptor.from(
        deviceId = deviceId,
        name = "DualSense Wireless Controller",
        vendorId = GamepadDeviceDescriptor.VENDOR_SONY,
        productId = GamepadDeviceDescriptor.PID_DUALSENSE,
        hasVibrator = true
    )

    private fun xboxDescriptor(deviceId: Int = 20) = GamepadDeviceDescriptor.from(
        deviceId = deviceId,
        name = "Xbox Wireless Controller",
        vendorId = GamepadDeviceDescriptor.VENDOR_MICROSOFT,
        productId = 0x0B13,
        hasVibrator = true
    )

    private fun switchProDescriptor(deviceId: Int = 30) = GamepadDeviceDescriptor.from(
        deviceId = deviceId,
        name = "Pro Controller",
        vendorId = GamepadDeviceDescriptor.VENDOR_NINTENDO,
        productId = GamepadDeviceDescriptor.PID_SWITCH_PRO,
        hasVibrator = false
    )

    @Test
    fun gamepadSourceDetectionStrictlySeparatesKeyboardsAndMice() {
        assertTrue(HardwareGamepadBridge.isGamepadSource(InputDevice.SOURCE_GAMEPAD))
        assertTrue(HardwareGamepadBridge.isGamepadSource(InputDevice.SOURCE_JOYSTICK))
        assertTrue(HardwareGamepadBridge.isGamepadSource(InputDevice.SOURCE_GAMEPAD or InputDevice.SOURCE_JOYSTICK))
        assertTrue(HardwareGamepadBridge.isGamepadSource(InputDevice.SOURCE_GAMEPAD or InputDevice.SOURCE_KEYBOARD))

        // Regular keyboard, DPAD remote, mouse, and touchscreen must NEVER match
        assertFalse(HardwareGamepadBridge.isGamepadSource(InputDevice.SOURCE_KEYBOARD))
        assertFalse(HardwareGamepadBridge.isGamepadSource(InputDevice.SOURCE_DPAD))
        assertFalse(HardwareGamepadBridge.isGamepadSource(InputDevice.SOURCE_MOUSE))
        assertFalse(HardwareGamepadBridge.isGamepadSource(InputDevice.SOURCE_TOUCHSCREEN))
        assertFalse(HardwareGamepadBridge.isGamepadSource(0))
    }

    @Test
    fun ps5DualSenseMapsAllButtonsTouchpadSticksTriggersAndDpadCleanly() {
        var now = 100L
        val emitted = mutableListOf<GamepadEmittedState>()
        val bridge = HardwareGamepadBridge(clockMs = { now }, onSnapshot = { emitted.add(it) })
        val slot = bridge.onDeviceAdded(dualSenseDescriptor(10))
        assertEquals(0, slot)

        // Face buttons, shoulders, thumbs, center, touchpad click (KEYCODE_BUTTON_14)
        val buttonPairs = listOf(
            KeyEvent.KEYCODE_BUTTON_A to GamepadButtons.SOUTH,
            KeyEvent.KEYCODE_BUTTON_B to GamepadButtons.EAST,
            KeyEvent.KEYCODE_BUTTON_X to GamepadButtons.WEST,
            KeyEvent.KEYCODE_BUTTON_Y to GamepadButtons.NORTH,
            KeyEvent.KEYCODE_BUTTON_L1 to GamepadButtons.LEFT_SHOULDER,
            KeyEvent.KEYCODE_BUTTON_R1 to GamepadButtons.RIGHT_SHOULDER,
            KeyEvent.KEYCODE_BUTTON_THUMBL to GamepadButtons.LEFT_THUMB,
            KeyEvent.KEYCODE_BUTTON_THUMBR to GamepadButtons.RIGHT_THUMB,
            KeyEvent.KEYCODE_BUTTON_START to GamepadButtons.START,
            KeyEvent.KEYCODE_BUTTON_SELECT to GamepadButtons.BACK,
            KeyEvent.KEYCODE_BUTTON_MODE to GamepadButtons.GUIDE,
            KeyEvent.KEYCODE_BUTTON_14 to GamepadButtons.TOUCHPAD
        )

        var expectedMask = 0
        for ((keyCode, bit) in buttonPairs) {
            val res = bridge.handleKeyEvent(deviceId = 10, keyCode = keyCode, isDown = true, nowMs = now)
            assertTrue(res.consumed)
            assertNotNull(res.emitted)
            expectedMask = expectedMask or bit
            assertEquals(expectedMask, res.emitted!!.snapshot.buttons)
            assertTrue("Button transition must be reliableEdge=true", res.emitted!!.reliableEdge)
        }

        // Release all buttons
        for ((keyCode, bit) in buttonPairs) {
            val res = bridge.handleKeyEvent(deviceId = 10, keyCode = keyCode, isDown = false, nowMs = now)
            assertTrue(res.consumed)
            expectedMask = expectedMask and bit.inv()
            assertEquals(expectedMask, res.emitted!!.snapshot.buttons)
            assertTrue(res.emitted!!.reliableEdge)
        }
        assertTrue(bridge.currentSnapshot(0).isNeutral())

        // Analog sticks (Android Y=-1 is UP -> Vela ly=+1) + analog triggers via LTRIGGER/RTRIGGER
        now += 10L
        val motion1 = bridge.handleMotionEvent(
            GamepadMotionInput(
                deviceId = 10,
                axisX = 1f,
                axisY = -1f, // Up -> +1f
                axisZ = -1f,
                axisRz = 1f, // Down -> -1f
                axisLTrigger = 1f,
                axisRTrigger = 0.5f,
                hasAnalogLeftTrigger = true,
                hasAnalogRightTrigger = true
            ),
            nowMs = now
        )
        assertNotNull(motion1)
        assertFalse(motion1!!.reliableEdge)
        // Diagonal (1, 1) clamped to unit circle: (~0.7071, +0.7071)
        assertEquals(0.7071f, motion1.snapshot.lx, 0.01f)
        assertEquals(0.7071f, motion1.snapshot.ly, 0.01f)
        assertEquals(-0.7071f, motion1.snapshot.rx, 0.01f)
        assertEquals(-0.7071f, motion1.snapshot.ry, 0.01f)
        assertEquals(255, motion1.snapshot.lt)
        assertTrue("Half trigger should be ~124", motion1.snapshot.rt in 120..130)

        // DualSense sending digital KEYCODE_BUTTON_R2 alongside analog RTRIGGER must NOT clobber rt to 255
        val r2Key = bridge.handleKeyEvent(deviceId = 10, keyCode = KeyEvent.KEYCODE_BUTTON_R2, isDown = true, nowMs = now)
        assertTrue(r2Key.consumed)
        assertTrue("Analog RT granularity must be preserved", bridge.currentSnapshot(0).rt in 120..130)

        // BRAKE / GAS trigger fallback axes work cleanly too
        now += 10L
        val motion2 = bridge.handleMotionEvent(
            GamepadMotionInput(
                deviceId = 10,
                axisBrake = 1f,
                axisGas = 1f,
                hasAnalogLeftTrigger = true,
                hasAnalogRightTrigger = true
            ),
            nowMs = now
        )
        assertNotNull(motion2)
        assertEquals(255, motion2!!.snapshot.lt)
        assertEquals(255, motion2.snapshot.rt)

        // D-pad KEYCODE_DPAD_UP ORed with AXIS_HAT_X=+1 must never clobber each other
        now += 10L
        bridge.handleKeyEvent(deviceId = 10, keyCode = KeyEvent.KEYCODE_DPAD_UP, isDown = true, nowMs = now)
        val hatRight = bridge.handleMotionEvent(
            GamepadMotionInput(deviceId = 10, axisHatX = 1f, axisHatY = 0f),
            nowMs = now
        )
        assertNotNull(hatRight)
        assertTrue(hatRight!!.reliableEdge) // buttons mask changed
        assertEquals(GamepadButtons.DPAD_UP or GamepadButtons.DPAD_RIGHT, hatRight.snapshot.buttons)

        // Returning hat to center clears DPAD_RIGHT while preserving held KEYCODE_DPAD_UP
        val hatCenter = bridge.handleMotionEvent(
            GamepadMotionInput(deviceId = 10, axisHatX = 0f, axisHatY = 0f),
            nowMs = now
        )
        assertNotNull(hatCenter)
        assertEquals(GamepadButtons.DPAD_UP, hatCenter!!.snapshot.buttons)
    }

    @Test
    fun xboxBackButtonMapsToBackOnlyForGamepadSourceAndRxRyFallbackWorks() {
        val bridge = HardwareGamepadBridge(clockMs = { 50L })
        bridge.onDeviceAdded(xboxDescriptor(20))

        // Xbox View/Back button on gamepad maps to BACK (never closes Activity)
        val padBackDown = bridge.handleKeyEvent(
            deviceId = 20,
            keyCode = KeyEvent.KEYCODE_BACK,
            isDown = true,
            sources = InputDevice.SOURCE_GAMEPAD,
            nowMs = 50L
        )
        assertTrue(padBackDown.consumed)
        assertEquals(GamepadButtons.BACK, padBackDown.emitted!!.snapshot.buttons)

        // Keyboard/system KEYCODE_BACK is NOT consumed
        val sysBack = bridge.handleKeyEvent(
            deviceId = 20,
            keyCode = KeyEvent.KEYCODE_BACK,
            isDown = true,
            sources = InputDevice.SOURCE_KEYBOARD,
            nowMs = 60L
        )
        assertFalse(sysBack.consumed)
        assertNull(sysBack.emitted)

        // Volume / Power keys are NEVER intercepted even on gamepad source
        for (sysKey in listOf(
            KeyEvent.KEYCODE_VOLUME_UP,
            KeyEvent.KEYCODE_VOLUME_DOWN,
            KeyEvent.KEYCODE_VOLUME_MUTE,
            KeyEvent.KEYCODE_POWER
        )) {
            val res = bridge.handleKeyEvent(
                deviceId = 20,
                keyCode = sysKey,
                isDown = true,
                sources = InputDevice.SOURCE_GAMEPAD,
                nowMs = 70L
            )
            assertFalse("System key $sysKey must never be consumed", res.consumed)
            assertNull(res.emitted)
        }

        // Right stick fallback to AXIS_RX / -AXIS_RY when Z/RZ absent
        val rxRy = bridge.handleMotionEvent(
            GamepadMotionInput(
                deviceId = 20,
                axisRx = 1f,
                axisRy = -1f, // Up -> +1f
                hasZOrRzAxis = false
            ),
            nowMs = 80L
        )
        assertNotNull(rxRy)
        assertEquals(0.7071f, rxRy!!.snapshot.rx, 0.01f)
        assertEquals(0.7071f, rxRy.snapshot.ry, 0.01f)
    }

    @Test
    fun switchProSwapsFaceButtonsByDefaultSupportsToggleAndDigitalTriggers() {
        val bridge = HardwareGamepadBridge(clockMs = { 100L })
        bridge.onDeviceAdded(switchProDescriptor(30))

        // Default config has swapNintendoFaceButtons = true:
        // Nintendo B (physical bottom) -> SOUTH (Xbox A); Nintendo A (right) -> EAST (Xbox B)
        // Nintendo Y (left) -> WEST (Xbox X); Nintendo X (top) -> NORTH (Xbox Y)
        assertEquals(
            GamepadButtons.EAST,
            bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_A, isDown = true, nowMs = 100L).emitted!!.snapshot.buttons
        )
        bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_A, isDown = false, nowMs = 101L)

        assertEquals(
            GamepadButtons.SOUTH,
            bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_B, isDown = true, nowMs = 102L).emitted!!.snapshot.buttons
        )
        bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_B, isDown = false, nowMs = 103L)

        assertEquals(
            GamepadButtons.NORTH,
            bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_X, isDown = true, nowMs = 104L).emitted!!.snapshot.buttons
        )
        bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_X, isDown = false, nowMs = 105L)

        assertEquals(
            GamepadButtons.WEST,
            bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_Y, isDown = true, nowMs = 106L).emitted!!.snapshot.buttons
        )
        bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_Y, isDown = false, nowMs = 107L)

        // Disabling swap restores raw mapping
        bridge.setSwapNintendoFaceButtons(false)
        assertEquals(
            GamepadButtons.SOUTH,
            bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_A, isDown = true, nowMs = 108L).emitted!!.snapshot.buttons
        )
        bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_A, isDown = false, nowMs = 109L)

        // Switch Pro digital ZL/ZR (KEYCODE_BUTTON_L2 / R2) -> 255 immediately and survive stick motion
        val l2Down = bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_L2, isDown = true, nowMs = 110L)
        assertTrue(l2Down.consumed)
        assertNotNull(l2Down.emitted)
        assertTrue(l2Down.emitted!!.reliableEdge)
        assertEquals(255, l2Down.emitted!!.snapshot.lt)

        val r2Down = bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_R2, isDown = true, nowMs = 111L)
        assertTrue(r2Down.consumed)
        assertEquals(255, r2Down.emitted!!.snapshot.lt)
        assertEquals(255, r2Down.emitted!!.snapshot.rt)

        // Stick motion with 0 analog triggers must keep digital L2/R2 at 255
        val stickMove = bridge.handleMotionEvent(
            GamepadMotionInput(deviceId = 30, axisX = 1f),
            nowMs = 120L
        )
        assertNotNull(stickMove)
        assertEquals(255, stickMove!!.snapshot.lt)
        assertEquals(255, stickMove.snapshot.rt)
        assertEquals(1f, stickMove.snapshot.lx, 0.001f)

        // Release digital L2/R2
        val l2Up = bridge.handleKeyEvent(30, KeyEvent.KEYCODE_BUTTON_L2, isDown = false, nowMs = 121L)
        assertEquals(0, l2Up.emitted!!.snapshot.lt)
        assertEquals(255, l2Up.emitted!!.snapshot.rt)
        assertTrue(l2Up.emitted!!.reliableEdge)
    }

    @Test
    fun radialDeadzoneAndTriggerDeadzoneRescaleSmoothlyWithoutJump() {
        // Inside default 0.08 deadzone -> exact (0, 0)
        assertEquals(0f to 0f, HardwareGamepadBridge.applyRadialDeadzone(0.08f, 0f, 0.08f))
        assertEquals(0f to 0f, HardwareGamepadBridge.applyRadialDeadzone(0.05f, 0.05f, 0.08f))

        // Just outside deadzone -> tiny smooth non-zero output (no step jump)
        val (justOutX, justOutY) = HardwareGamepadBridge.applyRadialDeadzone(0.085f, 0f, 0.08f)
        assertTrue("Expected tiny smooth value, got $justOutX", justOutX in 0.001f..0.01f)
        assertEquals(0f, justOutY, 0.0001f)

        // Exact midpoint: (0.54 - 0.08) / (1.0 - 0.08) = 0.5
        val (midX, midY) = HardwareGamepadBridge.applyRadialDeadzone(0.54f, 0f, 0.08f)
        assertEquals(0.5f, midX, 0.0001f)
        assertEquals(0f, midY, 0.0001f)

        // Full deflection on axis -> exact 1.0
        val (fullX, fullY) = HardwareGamepadBridge.applyRadialDeadzone(1f, 0f, 0.08f)
        assertEquals(1f, fullX, 0.0001f)
        assertEquals(0f, fullY, 0.0001f)

        // Diagonal corner (1, 1) -> clamped to unit circle magnitude 1.0
        val (diagX, diagY) = HardwareGamepadBridge.applyRadialDeadzone(1f, 1f, 0.10f)
        assertEquals(1.0, hypot(diagX.toDouble(), diagY.toDouble()), 0.001)

        // Deadzone config clamps to 0.05..0.15
        assertEquals(0.05f, HardwareGamepadConfig.sanitizeStickDeadzone(0.01f), 0.0001f)
        assertEquals(0.15f, HardwareGamepadConfig.sanitizeStickDeadzone(0.40f), 0.0001f)

        // Trigger deadzone
        assertEquals(0, HardwareGamepadBridge.applyTriggerDeadzone(0.03f, 0.03f))
        assertEquals(255, HardwareGamepadBridge.applyTriggerDeadzone(1.0f, 0.03f))
        assertTrue(HardwareGamepadBridge.applyTriggerDeadzone(0.04f, 0.03f) in 1..5)
    }

    @Test
    fun edgeDetectionBypassesAnalogThrottleAndEnforces250HzRateLimit() {
        val bridge = HardwareGamepadBridge(clockMs = { 0L })
        bridge.onDeviceAdded(xboxDescriptor(20))

        // First analog move at t=0 emits immediately (reliableEdge = false)
        val first = bridge.handleMotionEvent(GamepadMotionInput(deviceId = 20, axisX = 0.5f), nowMs = 0L)
        assertNotNull(first)
        assertFalse(first!!.reliableEdge)

        // Tiny move below epsilon (0.006f) is suppressed even after 10ms
        val tiny = bridge.handleMotionEvent(GamepadMotionInput(deviceId = 20, axisX = 0.502f), nowMs = 10L)
        assertNull(tiny)

        // Large move only 2ms after t=0 (after last emitted at t=0 -> wait: tiny didn't emit, so let's emit at t=10 first)
        val second = bridge.handleMotionEvent(GamepadMotionInput(deviceId = 20, axisX = 0.7f), nowMs = 10L)
        assertNotNull(second)
        assertFalse(second!!.reliableEdge)

        // Large analog move at t=12ms (< 4ms since t=10ms) is throttled
        val throttled = bridge.handleMotionEvent(GamepadMotionInput(deviceId = 20, axisX = 0.9f), nowMs = 12L)
        assertNull(throttled)

        // Button press at t=13ms (< 4ms since t=10ms) MUST bypass analog throttle with reliableEdge=true
        val btnEdge = bridge.handleKeyEvent(20, KeyEvent.KEYCODE_BUTTON_A, isDown = true, nowMs = 13L)
        assertNotNull(btnEdge.emitted)
        assertTrue(btnEdge.emitted!!.reliableEdge)
        assertEquals(GamepadButtons.SOUTH, btnEdge.emitted!!.snapshot.buttons)

        // Key repeat is consumed without emitting duplicate state
        val repeat = bridge.handleKeyEvent(20, KeyEvent.KEYCODE_BUTTON_A, isDown = true, repeatCount = 1, nowMs = 14L)
        assertTrue(repeat.consumed)
        assertNull(repeat.emitted)

        // Release button at t=14ms -> reliableEdge=true
        val btnUp = bridge.handleKeyEvent(20, KeyEvent.KEYCODE_BUTTON_A, isDown = false, nowMs = 14L)
        assertTrue(btnUp.emitted!!.reliableEdge)

        // Stick returning to neutral at t=15ms (only 1ms after last emit!) MUST emit reliableEdge=true immediately
        val neutralReturn = bridge.handleMotionEvent(GamepadMotionInput(deviceId = 20, axisX = 0f), nowMs = 15L)
        assertNotNull(neutralReturn)
        assertTrue(neutralReturn!!.reliableEdge)
        assertTrue(neutralReturn.snapshot.isNeutral())

        // After >= 4ms elapsed, analog move emits cleanly
        val resumed = bridge.handleMotionEvent(GamepadMotionInput(deviceId = 20, axisX = 0.6f), nowMs = 19L)
        assertNotNull(resumed)
        assertFalse(resumed!!.reliableEdge)
    }

    @Test
    fun hotPlugSlotManagementAssignsDeterministicallyAndZerosOnDisconnect() {
        val emitted = mutableListOf<GamepadEmittedState>()
        val bridge = HardwareGamepadBridge(clockMs = { 100L }, onSnapshot = { emitted.add(it) })

        assertEquals(0, bridge.onDeviceAdded(dualSenseDescriptor(1)))
        assertEquals(1, bridge.onDeviceAdded(xboxDescriptor(2)))
        assertEquals(2, bridge.onDeviceAdded(switchProDescriptor(3)))
        assertEquals(3, bridge.onDeviceAdded(dualSenseDescriptor(4)))
        // 5th controller rejected when all 4 slots are occupied
        assertNull(bridge.onDeviceAdded(xboxDescriptor(5)))

        assertEquals(listOf(1, 2, 3, 4), bridge.listConnectedDevices().map { it.deviceId })
        assertEquals(1, bridge.activeSlotForDevice(2))

        // Hold button and stick on slot 1 (deviceId = 2)
        bridge.handleKeyEvent(2, KeyEvent.KEYCODE_BUTTON_A, isDown = true, nowMs = 100L)
        bridge.handleMotionEvent(GamepadMotionInput(deviceId = 2, axisX = 1f), nowMs = 110L)
        assertFalse(bridge.currentSnapshot(1).isNeutral())

        // Disconnect deviceId = 2 -> must free slot 1 and emit zeroed neutral snapshot with reliableEdge=true
        val disconnectState = bridge.onDeviceRemoved(2)
        assertNotNull(disconnectState)
        assertEquals(1, disconnectState!!.snapshot.slot)
        assertTrue(disconnectState.snapshot.isNeutral())
        assertTrue(disconnectState.reliableEdge)
        assertNull(bridge.activeSlotForDevice(2))
        assertEquals(disconnectState, emitted.last())

        // Reconnecting / adding 5th device reuses lowest freed slot (1)
        assertEquals(1, bridge.onDeviceAdded(xboxDescriptor(5)))
        assertEquals(listOf(1, 5, 3, 4), bridge.listConnectedDevices().map { it.deviceId })

        // Hold button on slot 0, then resetAllSlots() zeros only non-neutral slots
        bridge.handleKeyEvent(1, KeyEvent.KEYCODE_BUTTON_X, isDown = true, nowMs = 120L)
        val reset = bridge.resetAllSlots()
        assertEquals(1, reset.size)
        assertEquals(0, reset[0].snapshot.slot)
        assertTrue(reset[0].snapshot.isNeutral())
        assertTrue(reset[0].reliableEdge)

        // Removing unknown deviceId returns null without emitting
        assertNull(bridge.onDeviceRemoved(999))
    }

    @Test
    fun releasingSingleStickOrTriggerWhileOtherInputsAreHeldBypassesThrottleAndEmitsReliableEdge() {
        val emitted = mutableListOf<GamepadEmittedState>()
        var now = 100L
        val bridge = HardwareGamepadBridge(clockMs = { now }, onSnapshot = { emitted.add(it) })
        assertEquals(0, bridge.onDeviceAdded(xboxDescriptor(1)))

        // Hold RT=1.0 and deflect right stick full right at t=100ms
        val drag = bridge.handleMotionEvent(
            GamepadMotionInput(deviceId = 1, axisZ = 1.0f, axisRTrigger = 1.0f),
            nowMs = 100L
        )
        assertNotNull(drag)
        assertEquals(1.0f, drag!!.snapshot.rx, 0.001f)
        assertEquals(255, drag.snapshot.rt)

        // Release right stick back to (0, 0) just 2ms later (< minAnalogIntervalMs) while RT stays held:
        // MUST bypass analog throttle and emit immediately with reliableEdge = true!
        now = 102L
        val rightStickRelease = bridge.handleMotionEvent(
            GamepadMotionInput(deviceId = 1, axisZ = 0f, axisRz = 0f, axisRTrigger = 1.0f),
            nowMs = 102L
        )
        assertNotNull(
            "Releasing right stick while RT is held must never be dropped by analog throttle",
            rightStickRelease
        )
        assertEquals(0f, rightStickRelease!!.snapshot.rx, 0.0001f)
        assertEquals(0f, rightStickRelease.snapshot.ry, 0.0001f)
        assertEquals(255, rightStickRelease.snapshot.rt)
        assertTrue(rightStickRelease.reliableEdge)

        // Deflect left stick at t=120ms, then release RT just 2ms later while left stick stays held:
        now = 120L
        assertNotNull(
            bridge.handleMotionEvent(
                GamepadMotionInput(deviceId = 1, axisX = 1.0f, axisRTrigger = 1.0f),
                nowMs = 120L
            )
        )
        now = 122L
        val triggerRelease = bridge.handleMotionEvent(
            GamepadMotionInput(deviceId = 1, axisX = 1.0f, axisRTrigger = 0f),
            nowMs = 122L
        )
        assertNotNull(
            "Releasing RT while left stick is held must bypass analog throttle",
            triggerRelease
        )
        assertEquals(1.0f, triggerRelease!!.snapshot.lx, 0.001f)
        assertEquals(0, triggerRelease.snapshot.rt)
        assertTrue(triggerRelease.reliableEdge)
    }

    @Test
    fun androidTvPhantomRemotesAreFilteredAndRealXboxAlwaysClaimsPlayerOneSlot() {
        // 1. Android TV system `virtual-search` (uinput, isVirtual=false, vid=0, pid=0, no joystick axes)
        //    MUST be rejected so it never steals a gamepad slot or triggers a connect toast.
        assertFalse(
            HardwareGamepadBridge.isEligibleHardwareGamepad(
                deviceId = 10,
                isVirtual = false,
                sources = InputDevice.SOURCE_GAMEPAD or InputDevice.SOURCE_DPAD or InputDevice.SOURCE_KEYBOARD,
                name = "virtual-search",
                vendorId = 0,
                productId = 0,
                hasJoystickAxes = false
            )
        )
        // 2. Real Xbox One controller (045e:02d1) and 2.4G generic HID air-mouse (0c45:8101)
        assertTrue(
            HardwareGamepadBridge.isEligibleHardwareGamepad(
                deviceId = 11,
                isVirtual = false,
                sources = InputDevice.SOURCE_GAMEPAD or InputDevice.SOURCE_JOYSTICK,
                name = "Microsoft X-Box One pad",
                vendorId = GamepadDeviceDescriptor.VENDOR_MICROSOFT,
                productId = 0x02D1,
                hasJoystickAxes = true
            )
        )

        val airMouse = GamepadDeviceDescriptor.from(
            deviceId = 5,
            name = "USB USB Device",
            vendorId = 0x0C45,
            productId = 0x8101,
            hasVibrator = false
        )
        val xboxOne = GamepadDeviceDescriptor.from(
            deviceId = 11,
            name = "Microsoft X-Box One pad",
            vendorId = GamepadDeviceDescriptor.VENDOR_MICROSOFT,
            productId = 0x02D1,
            hasVibrator = true
        )
        assertEquals(1, airMouse.slotPriority())
        assertEquals(3, xboxOne.slotPriority())

        // 3. Cold-boot sync: even though air-mouse has lower deviceId (5 < 11), Xbox MUST get Slot 0 (P1)
        val syncBridge = HardwareGamepadBridge(clockMs = { 100L })
        syncBridge.syncConnectedDescriptors(listOf(airMouse, xboxOne))
        assertEquals(0, syncBridge.activeSlotForDevice(11))
        assertEquals(1, syncBridge.activeSlotForDevice(5))

        // 4. Hot-plug preemption: air-mouse connects first into Slot 0 and holds a button, then Xbox
        //    hot-plugs later -> Xbox MUST preempt Slot 0 (emitting reliable neutral first) and demote air-mouse to Slot 1.
        val emitted = mutableListOf<GamepadEmittedState>()
        val hotPlugBridge = HardwareGamepadBridge(clockMs = { 200L }, onSnapshot = { emitted.add(it) })
        assertEquals(0, hotPlugBridge.onDeviceAdded(airMouse))
        hotPlugBridge.handleKeyEvent(deviceId = 5, keyCode = KeyEvent.KEYCODE_BUTTON_A, isDown = true, nowMs = 200L)
        assertFalse(hotPlugBridge.currentSnapshot(0).isNeutral())

        val xboxSlot = hotPlugBridge.onDeviceAdded(xboxOne)
        assertEquals(0, xboxSlot)
        assertEquals(0, hotPlugBridge.activeSlotForDevice(11))
        assertEquals(1, hotPlugBridge.activeSlotForDevice(5))
        assertTrue(
            "Preempting an active lower-priority Slot 0 must emit a reliable neutral snapshot first",
            emitted.last().snapshot.slot == 0 && emitted.last().snapshot.isNeutral() && emitted.last().reliableEdge
        )

        // 5. Equal-priority real controllers NEVER preempt an existing real Player 1
        val dualSense = dualSenseDescriptor(22)
        val dsSlot = hotPlugBridge.onDeviceAdded(dualSense)
        assertEquals(1, dsSlot) // DualSense (tier 3) preempts air-mouse (tier 1) on Slot 1, leaving Xbox on Slot 0!
        assertEquals(0, hotPlugBridge.activeSlotForDevice(11))
        assertEquals(1, hotPlugBridge.activeSlotForDevice(22))
        assertEquals(2, hotPlugBridge.activeSlotForDevice(5))
    }
}
