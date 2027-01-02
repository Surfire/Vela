package app.vela.android.ui

import android.view.KeyEvent
import android.view.MotionEvent
import app.vela.android.VIRTUAL_GAMEPAD_WIRE_NAME
import app.vela.android.announceHardwareGamepadSlotWithVirtualMigration
import app.vela.android.disconnectAnnouncedGamepadsDirect
import app.vela.android.flushActiveGamepadsToNeutralDirect
import app.vela.android.shouldRequestUnbufferedTouchDispatch
import app.vela.android.input.GamepadButtons
import app.vela.android.input.GamepadDeviceDescriptor
import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.GamepadHardwareProfile
import app.vela.android.input.GamepadTargetKind
import app.vela.android.input.HardwareGamepadBridge
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.resolveVirtualGamepadSlot
import app.vela.android.resolveVirtualGamepadTargetKind
import app.vela.android.session.ConnectedGamepadUiItem
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class GamepadWiringAndSettingsTest {

    @Test
    fun virtualGamepadSlotAllocatorPicksFirstFreeSlotAvoidingHardwareCollisions() {
        assertEquals(0, resolveVirtualGamepadSlot(emptySet()))
        assertEquals(1, resolveVirtualGamepadSlot(setOf(0)))
        assertEquals(0, resolveVirtualGamepadSlot(setOf(1)))
        assertEquals(2, resolveVirtualGamepadSlot(setOf(0, 1)))
        assertEquals(1, resolveVirtualGamepadSlot(setOf(0, 2, 3)))
        assertEquals(3, resolveVirtualGamepadSlot(setOf(0, 1, 2)))
        assertNull(resolveVirtualGamepadSlot(setOf(0, 1, 2, 3)))
    }

    @Test
    fun virtualGamepadTargetKindFollowsAutoAndExplicitEmulationOverrides() {
        assertEquals(GamepadTargetKind.XBOX_360, resolveVirtualGamepadTargetKind(GamepadEmulationMode.AUTO))
        assertEquals(GamepadTargetKind.XBOX_360, resolveVirtualGamepadTargetKind(GamepadEmulationMode.XBOX_360))
        assertEquals(GamepadTargetKind.DUALSHOCK_4, resolveVirtualGamepadTargetKind(GamepadEmulationMode.DUALSHOCK_4))
    }

    @Test
    fun hostDriverStatusUiDistinguishesMacosWindowsReadyMissingAndUnknown() {
        val macStatus = resolveHostDriverStatusUi(hostOs = "macos", driverReady = null, statusMessage = null)
        assertEquals(GamepadDriverBadgeTone.NEUTRAL, macStatus.tone)
        assertTrue(macStatus.badgeText.contains("macOS"))
        assertTrue(macStatus.detailText!!.contains("Windows"))

        val winReady = resolveHostDriverStatusUi(hostOs = "windows", driverReady = true, statusMessage = "ViGEmBus ready")
        assertEquals(GamepadDriverBadgeTone.READY, winReady.tone)
        assertEquals("ViGEmBus 就绪", winReady.badgeText)
        assertNull(winReady.detailText)

        val winMissing = resolveHostDriverStatusUi(
            hostOs = "windows",
            driverReady = false,
            statusMessage = "ViGEmBus driver missing"
        )
        assertEquals(GamepadDriverBadgeTone.WARNING, winMissing.tone)
        assertEquals("未安装 ViGEmBus", winMissing.badgeText)
        assertTrue(winMissing.detailText!!.contains("ViGEmBus"))

        val winUnknown = resolveHostDriverStatusUi(hostOs = "windows", driverReady = null, statusMessage = null)
        assertEquals(GamepadDriverBadgeTone.NEUTRAL, winUnknown.tone)
        assertEquals("待检测驱动", winUnknown.badgeText)
    }

    @Test
    fun gamepadSettingsLabelsSummaryAndStepSnappingAreDeterministic() {
        assertEquals("自动（推荐）", gamepadEmulationModeLabel(GamepadEmulationMode.AUTO))
        assertEquals("Xbox 360", gamepadEmulationModeLabel(GamepadEmulationMode.XBOX_360))
        assertEquals("PlayStation DS4", gamepadEmulationModeLabel(GamepadEmulationMode.DUALSHOCK_4))
        val caption = gamepadEmulationModeCaption()
        assertTrue(caption.contains("DS4") && caption.contains("×○□△"))
        assertTrue(caption.contains("Xbox 360") && caption.contains("震动"))

        assertEquals("P1", gamepadSlotLabel(0))
        assertEquals("P4", gamepadSlotLabel(3))
        assertEquals("P4", gamepadSlotLabel(99))
        assertEquals("P1", gamepadSlotLabel(-1))

        assertEquals("PS5 DualSense", gamepadProfileBadgeLabel(GamepadHardwareProfile.PLAYSTATION_DUALSENSE))
        assertEquals("Switch", gamepadProfileBadgeLabel(GamepadHardwareProfile.NINTENDO_SWITCH))

        assertEquals(0.05f, snapDeadzoneStep(0.01f), 0.0001f)
        assertEquals(0.09f, snapDeadzoneStep(0.088f), 0.0001f)
        assertEquals(0.15f, snapDeadzoneStep(0.30f), 0.0001f)

        assertEquals(0.0f, snapRumbleIntensityStep(-0.1f), 0.0001f)
        assertEquals(0.85f, snapRumbleIntensityStep(0.84f), 0.0001f)
        assertEquals(1.0f, snapRumbleIntensityStep(1.2f), 0.0001f)

        assertEquals(0.10f, snapVirtualOpacityStep(0.01f), 0.0001f)
        assertEquals(0.50f, snapVirtualOpacityStep(0.51f), 0.0001f)
        assertEquals(1.00f, snapVirtualOpacityStep(1.2f), 0.0001f)
        assertEquals(0.75f, snapVirtualScaleStep(0.5f), 0.0001f)
        assertEquals(1.35f, snapVirtualScaleStep(2.0f), 0.0001f)
        assertEquals(0.50f, snapLookSensitivityStep(0.1f), 0.0001f)
        assertEquals(2.00f, snapLookSensitivityStep(3.0f), 0.0001f)
        assertTrue(virtualRightZoneModeLabel(VirtualRightZoneMode.TWIN_STICK).contains("Twin-Stick"))
        assertTrue(virtualRightZoneModeLabel(VirtualRightZoneMode.SWIPE_LOOK).contains("Swipe Look"))

        assertEquals(10, resolveSessionTopStatusInsetDp(showWindowsUnlockBar = false, virtualGamepadVisible = false))
        assertEquals(44, resolveSessionTopStatusInsetDp(showWindowsUnlockBar = false, virtualGamepadVisible = true))
        assertEquals(64, resolveSessionTopStatusInsetDp(showWindowsUnlockBar = true, virtualGamepadVisible = true))
        assertEquals(64, resolveSessionTopStatusInsetDp(showWindowsUnlockBar = true, virtualGamepadVisible = false))

        assertTrue(
            isDefaultGamepadSettings(
                emulationMode = VelaAppPrefs.DEFAULT_GAMEPAD_EMULATION_MODE,
                stickDeadzone = VelaAppPrefs.DEFAULT_GAMEPAD_STICK_DEADZONE,
                swapNintendoButtons = VelaAppPrefs.DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS,
                rumbleEnabled = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_ENABLED,
                rumbleIntensity = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_INTENSITY,
                phoneRumbleFallback = VelaAppPrefs.DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK
            )
        )
        assertFalse(
            isDefaultGamepadSettings(
                emulationMode = VelaAppPrefs.DEFAULT_GAMEPAD_EMULATION_MODE,
                stickDeadzone = VelaAppPrefs.DEFAULT_GAMEPAD_STICK_DEADZONE,
                swapNintendoButtons = VelaAppPrefs.DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS,
                rumbleEnabled = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_ENABLED,
                rumbleIntensity = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_INTENSITY,
                phoneRumbleFallback = VelaAppPrefs.DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK,
                virtualGamepadConfig = VirtualGamepadConfig.DEFAULT.copy(opacity = 0.20f)
            )
        )
        assertFalse(
            isDefaultGamepadSettings(
                emulationMode = GamepadEmulationMode.DUALSHOCK_4,
                stickDeadzone = VelaAppPrefs.DEFAULT_GAMEPAD_STICK_DEADZONE,
                swapNintendoButtons = VelaAppPrefs.DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS,
                rumbleEnabled = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_ENABLED,
                rumbleIntensity = VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_INTENSITY,
                phoneRumbleFallback = VelaAppPrefs.DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK
            )
        )

        val xbox = ConnectedGamepadUiItem(
            slot = 0,
            descriptor = GamepadDeviceDescriptor.from(
                deviceId = 10,
                name = "Xbox Wireless Controller",
                vendorId = GamepadDeviceDescriptor.VENDOR_MICROSOFT,
                productId = 0x0B13,
                hasVibrator = true
            )
        )
        assertTrue(
            formatGamepadMoreSheetSummary(emptyList(), virtualGamepadVisible = false, GamepadEmulationMode.AUTO)
                .contains("未连接")
        )
        assertTrue(
            formatGamepadMoreSheetSummary(emptyList(), virtualGamepadVisible = true, GamepadEmulationMode.XBOX_360)
                .contains("虚拟手柄")
        )
        assertTrue(
            formatGamepadMoreSheetSummary(listOf(xbox), virtualGamepadVisible = false, GamepadEmulationMode.AUTO)
                .contains("Xbox Wireless Controller")
        )
        assertTrue(
            formatGamepadMoreSheetSummary(listOf(xbox), virtualGamepadVisible = true, GamepadEmulationMode.DUALSHOCK_4)
                .contains("+ 虚拟手柄")
        )
    }

    @Test
    fun hardwareCollisionWithVirtualSlotStopsRumbleFlushesNeutralMigratesVirtualAndReannouncesHardware() {
        val dualSense = GamepadDeviceDescriptor.from(
            deviceId = 42,
            name = "DualSense Wireless Controller",
            vendorId = GamepadDeviceDescriptor.VENDOR_SONY,
            productId = GamepadDeviceDescriptor.PID_DUALSENSE,
            hasVibrator = true
        )
        // Virtual gamepad already occupies and was announced on slot 0 as Xbox 360
        val announced = linkedSetOf(0)
        val events = mutableListOf<String>()

        val result = announceHardwareGamepadSlotWithVirtualMigration(
            hardwareSlot = 0,
            hardwareDescriptor = dualSense,
            occupiedHardwareSlots = setOf(0),
            virtualGamepadVisible = true,
            activeVirtualGamepadSlot = 0,
            emulationMode = GamepadEmulationMode.AUTO,
            isConnected = true,
            announcedHostGamepadSlots = announced,
            stopSlotRumble = { slot -> events.add("stopRumble($slot)") },
            sendNeutralState = { snap ->
                assertTrue(snap.isNeutral())
                events.add("neutral(${snap.slot})")
            },
            sendGamepadConnect = { slot, kind, name ->
                events.add("connect($slot,$kind,$name)")
            }
        )

        assertTrue(result.collidedWithVirtual)
        assertEquals(1, result.nextVirtualGamepadSlot)
        assertFalse(result.virtualGamepadPausedFull)
        assertTrue(result.resetVirtualGamepad)
        assertEquals(setOf(0, 1), announced)
        assertEquals(
            listOf(
                "stopRumble(0)",
                "neutral(0)",
                "connect(1,${GamepadTargetKind.XBOX_360},$VIRTUAL_GAMEPAD_WIRE_NAME)",
                "connect(0,${GamepadTargetKind.DUALSHOCK_4},DualSense Wireless Controller)"
            ),
            events
        )
    }

    @Test
    fun hardwareCollisionWhenAllFourSlotsFullPausesVirtualPadAndStillAnnouncesFourthController() {
        val fourthXbox = GamepadDeviceDescriptor.from(
            deviceId = 99,
            name = "Xbox Wireless Controller",
            vendorId = GamepadDeviceDescriptor.VENDOR_MICROSOFT,
            productId = 0x0B13,
            hasVibrator = true
        )
        val announced = linkedSetOf(0, 1, 2, 3)
        val events = mutableListOf<String>()

        val result = announceHardwareGamepadSlotWithVirtualMigration(
            hardwareSlot = 3,
            hardwareDescriptor = fourthXbox,
            occupiedHardwareSlots = setOf(0, 1, 2, 3),
            virtualGamepadVisible = true,
            activeVirtualGamepadSlot = 3,
            emulationMode = GamepadEmulationMode.AUTO,
            isConnected = true,
            announcedHostGamepadSlots = announced,
            stopSlotRumble = { slot -> events.add("stopRumble($slot)") },
            sendNeutralState = { snap -> events.add("neutral(${snap.slot})") },
            sendGamepadConnect = { slot, kind, name -> events.add("connect($slot,$kind,$name)") }
        )

        assertTrue(result.collidedWithVirtual)
        assertNull(result.nextVirtualGamepadSlot)
        assertTrue(result.virtualGamepadPausedFull)
        assertTrue(result.resetVirtualGamepad)
        assertEquals(
            listOf(
                "stopRumble(3)",
                "neutral(3)",
                "connect(3,${GamepadTargetKind.XBOX_360},Xbox Wireless Controller)"
            ),
            events
        )
    }

    @Test
    fun firstDiscoveryPreRegistrationEmitsGamepadConnectBeforeFirstGamepadState() {
        val dualSense = GamepadDeviceDescriptor.from(
            deviceId = 77,
            name = "DualSense Wireless Controller",
            vendorId = GamepadDeviceDescriptor.VENDOR_SONY,
            productId = GamepadDeviceDescriptor.PID_DUALSENSE,
            hasVibrator = true
        )
        val wireLog = mutableListOf<String>()
        val announced = linkedSetOf(0)
        val bridge = HardwareGamepadBridge(
            clockMs = { 1000L },
            onSnapshot = { emitted ->
                wireLog.add("state(${emitted.snapshot.slot},buttons=${emitted.snapshot.buttons},reliable=${emitted.reliableEdge})")
            }
        )

        // Pre-register before processing the first key event (matching dispatchKeyEvent/onGenericMotionEvent fix)
        val slot = bridge.onDeviceAdded(dualSense)
        assertEquals(0, slot)
        announceHardwareGamepadSlotWithVirtualMigration(
            hardwareSlot = slot!!,
            hardwareDescriptor = dualSense,
            occupiedHardwareSlots = setOf(slot),
            virtualGamepadVisible = true,
            activeVirtualGamepadSlot = 0,
            emulationMode = GamepadEmulationMode.AUTO,
            isConnected = true,
            announcedHostGamepadSlots = announced,
            stopSlotRumble = { s -> wireLog.add("stopRumble($s)") },
            sendNeutralState = { snap -> wireLog.add("neutral(${snap.slot})") },
            sendGamepadConnect = { s, kind, name -> wireLog.add("connect($s,$kind,$name)") },
            forceAnnounceHardware = true
        )

        val keyResult = bridge.handleKeyEvent(
            deviceId = 77,
            keyCode = KeyEvent.KEYCODE_BUTTON_A,
            isDown = true,
            nowMs = 1000L
        )
        assertTrue(keyResult.consumed)
        assertNotNull(keyResult.emitted)

        val connectIdx = wireLog.indexOf("connect(0,${GamepadTargetKind.DUALSHOCK_4},DualSense Wireless Controller)")
        val stateIdx = wireLog.indexOf("state(0,buttons=${GamepadButtons.SOUTH},reliable=true)")
        assertTrue("GamepadConnect must be sent before first GamepadState: $wireLog", connectIdx in 0 until stateIdx)
    }

    @Test
    fun disconnectAndNeutralFlushEmitNeutralFramesEvenWhenSwitchTransitionBlocksInput() {
        var switchTransitionBlockingInput = false
        val wireLog = mutableListOf<String>()
        val bridge = HardwareGamepadBridge(
            clockMs = { 2000L },
            onSnapshot = { emitted ->
                // Mirrors SessionActivity.dispatchGamepadSnapshot gate
                if (!switchTransitionBlockingInput) {
                    wireLog.add("gatedState(${emitted.snapshot.slot},neutral=${emitted.snapshot.isNeutral()})")
                }
            }
        )
        val xbox = GamepadDeviceDescriptor.from(
            deviceId = 55,
            name = "Xbox Wireless Controller",
            vendorId = GamepadDeviceDescriptor.VENDOR_MICROSOFT,
            productId = 0x0B13,
            hasVibrator = true
        )
        assertEquals(0, bridge.onDeviceAdded(xbox))

        // Hold SOUTH on hardware slot 0 while virtual pad is active on slot 1
        assertTrue(bridge.handleKeyEvent(55, KeyEvent.KEYCODE_BUTTON_A, isDown = true, nowMs = 2000L).consumed)
        assertFalse(bridge.currentSnapshot(0).isNeutral())
        wireLog.clear()

        // Arm host-switch transition input blocking (just like switchToExistingHost -> armSwitchTransitionPreview)
        switchTransitionBlockingInput = true
        val announcedForSwitch = linkedSetOf(0, 1)

        disconnectAnnouncedGamepadsDirect(
            hardwareGamepadBridge = bridge,
            announcedHostGamepadSlots = announcedForSwitch,
            sendDisconnectControl = true,
            sendNeutralState = { snap ->
                assertTrue(snap.isNeutral())
                wireLog.add("directNeutral(${snap.slot})")
            },
            sendGamepadDisconnect = { slot ->
                wireLog.add("disconnect($slot)")
            }
        )

        assertTrue(announcedForSwitch.isEmpty())
        assertTrue(bridge.currentSnapshot(0).isNeutral())
        assertEquals(
            listOf(
                "directNeutral(0)",
                "disconnect(0)",
                "directNeutral(1)",
                "disconnect(1)"
            ),
            wireLog
        )

        // Subsequent flushActiveGamepadsToNeutralDirect after disconnect sends no stray post-disconnect state
        wireLog.clear()
        val postDisconnectFlushed = flushActiveGamepadsToNeutralDirect(
            hardwareGamepadBridge = bridge,
            isConnected = true,
            activeVirtualGamepadSlot = 1,
            announcedHostGamepadSlots = announcedForSwitch,
            sendNeutralState = { snap -> wireLog.add("directNeutral(${snap.slot})") }
        )
        assertTrue(postDisconnectFlushed.isEmpty())
        assertTrue(wireLog.isEmpty())

        // Now test focus-loss / transition flush while still connected AND switchTransitionBlockingInput = true
        assertTrue(bridge.handleKeyEvent(55, KeyEvent.KEYCODE_BUTTON_B, isDown = true, nowMs = 2050L).consumed)
        assertFalse(bridge.currentSnapshot(0).isNeutral())
        wireLog.clear()

        val activeAnnounced = setOf(0, 1)
        val flushedSlots = flushActiveGamepadsToNeutralDirect(
            hardwareGamepadBridge = bridge,
            isConnected = true,
            activeVirtualGamepadSlot = 1,
            announcedHostGamepadSlots = activeAnnounced,
            sendNeutralState = { snap ->
                assertTrue(snap.isNeutral())
                wireLog.add("directNeutral(${snap.slot})")
            }
        )
        assertEquals(listOf(0, 1), flushedSlots)
        assertEquals(listOf("directNeutral(0)", "directNeutral(1)"), wireLog)
        assertTrue(bridge.currentSnapshot(0).isNeutral())

        // Verify when switchTransitionBlockingInput = false (e.g. onPause), neutral is NOT double-sent
        switchTransitionBlockingInput = false
        assertTrue(bridge.handleKeyEvent(55, KeyEvent.KEYCODE_BUTTON_X, isDown = true, nowMs = 2100L).consumed)
        wireLog.clear()
        val announcedForPause = linkedSetOf(0)
        disconnectAnnouncedGamepadsDirect(
            hardwareGamepadBridge = bridge,
            announcedHostGamepadSlots = announcedForPause,
            sendDisconnectControl = true,
            sendNeutralState = { snap -> wireLog.add("directNeutral(${snap.slot})") },
            sendGamepadDisconnect = { slot -> wireLog.add("disconnect($slot)") }
        )
        assertEquals(listOf("directNeutral(0)", "disconnect(0)"), wireLog)
    }

    @Test
    fun unbufferedTouchDispatchRequestedOnlyOnActionDownWhenVirtualGamepadActiveOutsideEditMode() {
        assertTrue(
            shouldRequestUnbufferedTouchDispatch(
                actionMasked = MotionEvent.ACTION_DOWN,
                virtualGamepadVisible = true,
                virtualGamepadEditMode = false
            )
        )
        assertFalse(
            shouldRequestUnbufferedTouchDispatch(
                actionMasked = MotionEvent.ACTION_MOVE,
                virtualGamepadVisible = true,
                virtualGamepadEditMode = false
            )
        )
        assertFalse(
            shouldRequestUnbufferedTouchDispatch(
                actionMasked = MotionEvent.ACTION_UP,
                virtualGamepadVisible = true,
                virtualGamepadEditMode = false
            )
        )
        assertFalse(
            shouldRequestUnbufferedTouchDispatch(
                actionMasked = MotionEvent.ACTION_DOWN,
                virtualGamepadVisible = false,
                virtualGamepadEditMode = false
            )
        )
        assertFalse(
            shouldRequestUnbufferedTouchDispatch(
                actionMasked = MotionEvent.ACTION_DOWN,
                virtualGamepadVisible = true,
                virtualGamepadEditMode = true
            )
        )
    }

    @Test
    fun gamepadSettingsVisibilityCollapsesOnMacosAndDisclosesProgressivelyOnWindows() {
        val macVis = resolveGamepadSettingsVisibility(
            hostOs = "macos",
            virtualGamepadVisible = true,
            connectedHardwareCount = 1
        )
        assertFalse(macVis.hostSupportsGamepad)
        assertFalse(macVis.showVirtualTuning)
        assertFalse(macVis.showHardwareSwapOption)
        assertFalse(macVis.showStickDeadzone)
        assertFalse(macVis.showEmulationAndRumble)

        val winIdle = resolveGamepadSettingsVisibility(
            hostOs = "windows",
            virtualGamepadVisible = false,
            connectedHardwareCount = 0
        )
        assertTrue(winIdle.hostSupportsGamepad)
        assertFalse(winIdle.showVirtualTuning)
        assertFalse(winIdle.showHardwareSwapOption)
        assertFalse(winIdle.showStickDeadzone)
        assertFalse(winIdle.showEmulationAndRumble)

        val winVirtualOnly = resolveGamepadSettingsVisibility(
            hostOs = "windows",
            virtualGamepadVisible = true,
            connectedHardwareCount = 0
        )
        assertTrue(winVirtualOnly.showVirtualTuning)
        assertFalse(winVirtualOnly.showHardwareSwapOption)
        assertTrue(winVirtualOnly.showStickDeadzone)
        assertTrue(winVirtualOnly.showEmulationAndRumble)

        val winHardwareOnly = resolveGamepadSettingsVisibility(
            hostOs = "windows",
            virtualGamepadVisible = false,
            connectedHardwareCount = 1
        )
        assertFalse(winHardwareOnly.showVirtualTuning)
        assertTrue(winHardwareOnly.showHardwareSwapOption)
        assertTrue(winHardwareOnly.showStickDeadzone)
        assertTrue(winHardwareOnly.showEmulationAndRumble)
    }
}
