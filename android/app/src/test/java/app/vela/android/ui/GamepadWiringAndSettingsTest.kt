package app.vela.android.ui

import app.vela.android.input.GamepadDeviceDescriptor
import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.GamepadHardwareProfile
import app.vela.android.input.GamepadTargetKind
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.resolveVirtualGamepadSlot
import app.vela.android.resolveVirtualGamepadTargetKind
import app.vela.android.session.ConnectedGamepadUiItem
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
}
