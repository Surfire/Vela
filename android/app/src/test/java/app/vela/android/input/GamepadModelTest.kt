package app.vela.android.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GamepadModelTest {

    @Test
    fun wireConstantsAndButtonMasksMatchProtocolSpec() {
        assertEquals(5, FAST_INPUT_OP_GAMEPAD_STATE)
        assertEquals(4, GAMEPAD_MAX_SLOTS)
        assertEquals(0x03, GAMEPAD_FLAG_SLOT_MASK)
        assertEquals(0x10, GAMEPAD_FLAG_RELIABLE_EDGE)

        val allBits = listOf(
            GamepadButtons.DPAD_UP to 0x0001,
            GamepadButtons.DPAD_DOWN to 0x0002,
            GamepadButtons.DPAD_LEFT to 0x0004,
            GamepadButtons.DPAD_RIGHT to 0x0008,
            GamepadButtons.START to 0x0010,
            GamepadButtons.BACK to 0x0020,
            GamepadButtons.LEFT_THUMB to 0x0040,
            GamepadButtons.RIGHT_THUMB to 0x0080,
            GamepadButtons.LEFT_SHOULDER to 0x0100,
            GamepadButtons.RIGHT_SHOULDER to 0x0200,
            GamepadButtons.GUIDE to 0x0400,
            GamepadButtons.TOUCHPAD to 0x0800,
            GamepadButtons.SOUTH to 0x1000,
            GamepadButtons.EAST to 0x2000,
            GamepadButtons.WEST to 0x4000,
            GamepadButtons.NORTH to 0x8000
        )

        var combined = 0
        for ((actual, expected) in allBits) {
            assertEquals(expected, actual)
            assertEquals("Button bit 0x${expected.toString(16)} must not overlap", 0, combined and actual)
            combined = combined or actual
        }
        assertEquals(0xFFFF, combined)
        assertEquals(GamepadButtons.ALL_MASK, combined)
    }

    @Test
    fun targetKindWireValuesAndParsingHandleSerdeAndAliases() {
        assertEquals("xbox360", GamepadTargetKind.XBOX_360.wireValue)
        assertEquals("dual_shock4", GamepadTargetKind.DUALSHOCK_4.wireValue)

        assertEquals(GamepadTargetKind.DUALSHOCK_4, GamepadTargetKind.fromWire("dual_shock4"))
        assertEquals(GamepadTargetKind.DUALSHOCK_4, GamepadTargetKind.fromWire("dualshock4"))
        assertEquals(GamepadTargetKind.DUALSHOCK_4, GamepadTargetKind.fromWire("PS4"))
        assertEquals(GamepadTargetKind.DUALSHOCK_4, GamepadTargetKind.fromWire("ps5"))
        assertEquals(GamepadTargetKind.DUALSHOCK_4, GamepadTargetKind.fromWire("DualSense"))
        assertEquals(GamepadTargetKind.XBOX_360, GamepadTargetKind.fromWire("xbox360"))
        assertEquals(GamepadTargetKind.XBOX_360, GamepadTargetKind.fromWire("xbox_360"))
        assertEquals(GamepadTargetKind.XBOX_360, GamepadTargetKind.fromWire("unknown"))
        assertEquals(GamepadTargetKind.XBOX_360, GamepadTargetKind.fromWire(null))

        assertEquals(GamepadEmulationMode.AUTO, GamepadEmulationMode.fromPrefKey("auto"))
        assertEquals(GamepadEmulationMode.XBOX_360, GamepadEmulationMode.fromPrefKey("xbox360"))
        assertEquals(GamepadEmulationMode.DUALSHOCK_4, GamepadEmulationMode.fromPrefKey("dual_shock4"))
        assertEquals(GamepadEmulationMode.DUALSHOCK_4, GamepadEmulationMode.fromPrefKey("dualshock4"))
        assertEquals(GamepadEmulationMode.AUTO, GamepadEmulationMode.fromPrefKey(null))
    }

    @Test
    fun deviceProfileDetectionCoversSonyNintendoMicrosoftAndNameFallbacks() {
        // Sony VID + PID
        assertEquals(
            GamepadHardwareProfile.PLAYSTATION_DUALSENSE,
            GamepadDeviceDescriptor.detectProfile(0x054C, 0x0CE6, "Sony Controller")
        )
        assertEquals(
            GamepadHardwareProfile.PLAYSTATION_DUALSENSE,
            GamepadDeviceDescriptor.detectProfile(0x054C, 0x0DF2, "DualSense Edge")
        )
        assertEquals(
            GamepadHardwareProfile.PLAYSTATION_DUALSHOCK,
            GamepadDeviceDescriptor.detectProfile(0x054C, 0x05C4, "Wireless Controller")
        )
        assertEquals(
            GamepadHardwareProfile.PLAYSTATION_DUALSHOCK,
            GamepadDeviceDescriptor.detectProfile(0x054C, 0x09CC, "Wireless Controller")
        )

        // Name fallback when VID/PID is 0 (e.g. Bluetooth HID wrappers): DualSense must win over "Wireless Controller"
        assertEquals(
            GamepadHardwareProfile.PLAYSTATION_DUALSENSE,
            GamepadDeviceDescriptor.detectProfile(0, 0, "DualSense Wireless Controller")
        )
        assertEquals(
            GamepadHardwareProfile.PLAYSTATION_DUALSHOCK,
            GamepadDeviceDescriptor.detectProfile(0, 0, "Wireless Controller")
        )
        assertEquals(
            GamepadHardwareProfile.PLAYSTATION_DUALSHOCK,
            GamepadDeviceDescriptor.detectProfile(0, 0, "DUALSHOCK 4")
        )

        // Nintendo VID + PID and name fallback
        assertEquals(
            GamepadHardwareProfile.NINTENDO_SWITCH,
            GamepadDeviceDescriptor.detectProfile(0x057E, 0x2009, "Gamepad")
        )
        assertEquals(
            GamepadHardwareProfile.NINTENDO_SWITCH,
            GamepadDeviceDescriptor.detectProfile(0x057E, 0x2006, "Gamepad")
        )
        assertEquals(
            GamepadHardwareProfile.NINTENDO_SWITCH,
            GamepadDeviceDescriptor.detectProfile(0x057E, 0x2007, "Gamepad")
        )
        assertEquals(
            GamepadHardwareProfile.NINTENDO_SWITCH,
            GamepadDeviceDescriptor.detectProfile(0x057E, 0x200E, "Gamepad")
        )
        assertEquals(
            GamepadHardwareProfile.NINTENDO_SWITCH,
            GamepadDeviceDescriptor.detectProfile(0, 0, "Pro Controller")
        )
        assertEquals(
            GamepadHardwareProfile.NINTENDO_SWITCH,
            GamepadDeviceDescriptor.detectProfile(0, 0, "Nintendo Joy-Con (L/R)")
        )

        // Microsoft VID and name fallback
        assertEquals(
            GamepadHardwareProfile.XBOX,
            GamepadDeviceDescriptor.detectProfile(0x045E, 0x0B13, "Controller")
        )
        assertEquals(
            GamepadHardwareProfile.XBOX,
            GamepadDeviceDescriptor.detectProfile(0, 0, "Xbox Wireless Controller")
        )

        // Generic fallback
        assertEquals(
            GamepadHardwareProfile.GENERIC,
            GamepadDeviceDescriptor.detectProfile(0x2DC8, 0x3106, "8BitDo Ultimate 2.4g")
        )
    }

    @Test
    fun defaultTargetKindRespectsAutoAndExplicitModes() {
        val dualSense = GamepadDeviceDescriptor.from(1, "DualSense", 0x054C, 0x0CE6, true)
        val dualShock = GamepadDeviceDescriptor.from(2, "DualShock 4", 0x054C, 0x09CC, true)
        val xbox = GamepadDeviceDescriptor.from(3, "Xbox Series", 0x045E, 0x0B13, true)
        val switchPro = GamepadDeviceDescriptor.from(4, "Pro Controller", 0x057E, 0x2009, false)
        val generic = GamepadDeviceDescriptor.from(5, "Generic Pad", 0x1234, 0x5678, false)

        // AUTO: PlayStation -> DUALSHOCK_4, all others -> XBOX_360
        assertEquals(GamepadTargetKind.DUALSHOCK_4, dualSense.defaultTargetKind(GamepadEmulationMode.AUTO))
        assertEquals(GamepadTargetKind.DUALSHOCK_4, dualShock.defaultTargetKind(GamepadEmulationMode.AUTO))
        assertEquals(GamepadTargetKind.XBOX_360, xbox.defaultTargetKind(GamepadEmulationMode.AUTO))
        assertEquals(GamepadTargetKind.XBOX_360, switchPro.defaultTargetKind(GamepadEmulationMode.AUTO))
        assertEquals(GamepadTargetKind.XBOX_360, generic.defaultTargetKind(GamepadEmulationMode.AUTO))

        // Explicit overrides
        assertEquals(GamepadTargetKind.XBOX_360, dualSense.defaultTargetKind(GamepadEmulationMode.XBOX_360))
        assertEquals(GamepadTargetKind.DUALSHOCK_4, xbox.defaultTargetKind(GamepadEmulationMode.DUALSHOCK_4))
    }

    @Test
    fun snapshotPackingFlagsAndNeutralSemanticsAreExact() {
        val neutral = GamepadSnapshot.neutral(slot = 2)
        assertTrue(neutral.isNeutral())
        assertEquals(2, neutral.fastInputFlags(reliableEdge = false))
        assertEquals(0x12, neutral.fastInputFlags(reliableEdge = true))

        val active = GamepadSnapshot(
            slot = 3,
            buttons = GamepadButtons.SOUTH or GamepadButtons.RIGHT_SHOULDER,
            lx = 0.5f,
            ly = -0.25f,
            rx = -1f,
            ry = 1f,
            lt = 173,
            rt = 42
        )
        assertFalse(active.isNeutral())
        assertEquals(0x03, active.fastInputFlags(reliableEdge = false))
        assertEquals(0x13, active.fastInputFlags(reliableEdge = true))

        // Trigger packing/unpacking round-trip across boundaries
        val samples = listOf(0 to 0, 255 to 0, 0 to 255, 255 to 255, 173 to 42, 1 to 254)
        for ((lt, rt) in samples) {
            val snap = GamepadSnapshot(lt = lt, rt = rt)
            val packed = snap.packTriggers()
            assertEquals(lt to rt, GamepadSnapshot.unpackTriggers(packed))
            assertEquals(lt to rt, snap.unpackTriggers(packed))
        }
        assertEquals(0 to 0, GamepadSnapshot.unpackTriggers(Float.NaN))
        assertEquals(0 to 0, GamepadSnapshot.unpackTriggers(-5f))
        assertEquals(255 to 255, GamepadSnapshot.unpackTriggers(999999f))

        // Sanitization clamps out-of-range and non-finite inputs cleanly
        val dirty = GamepadSnapshot(
            slot = 99,
            buttons = 0x1FFFF,
            lx = Float.NaN,
            ly = -0.0f,
            rx = 5f,
            ry = -5f,
            lt = -10,
            rt = 400
        ).sanitized()
        assertEquals(3, dirty.slot)
        assertEquals(0xFFFF, dirty.buttons)
        assertEquals(0f, dirty.lx, 0f)
        assertEquals(0f, dirty.ly, 0f)
        assertEquals(1f, dirty.rx, 0f)
        assertEquals(-1f, dirty.ry, 0f)
        assertEquals(0, dirty.lt)
        assertEquals(255, dirty.rt)
    }

    @Test
    fun rumbleCommandStopAndSanitizeBehaveCleanly() {
        assertTrue(GamepadRumbleCommand(slot = 0, largeMotor = 0, smallMotor = 0, durationMs = 0).isStop)
        assertFalse(GamepadRumbleCommand(slot = 0, largeMotor = 1, smallMotor = 0, durationMs = 50).isStop)

        val sanitized = GamepadRumbleCommand(slot = -2, largeMotor = 300, smallMotor = -5, durationMs = -10).sanitized()
        assertEquals(0, sanitized.slot)
        assertEquals(255, sanitized.largeMotor)
        assertEquals(0, sanitized.smallMotor)
        assertEquals(0, sanitized.durationMs)
    }
}
