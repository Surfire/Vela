package app.vela.android.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GamepadRumbleEngineTest {

    private data class HwCall(
        val slot: Int,
        val deviceId: Int?,
        val large: Int,
        val small: Int,
        val durationMs: Int
    )

    private data class PhoneCall(
        val amplitude: Int,
        val durationMs: Int
    )

    private class FakeRumbleSink(
        var hardwareSupportedDeviceIds: Set<Int> = emptySet()
    ) : RumbleSink {
        val hwCalls = mutableListOf<HwCall>()
        val hwCancels = mutableListOf<Pair<Int, Int?>>()
        val phoneCalls = mutableListOf<PhoneCall>()
        var phoneCancelCount = 0
        var cancelAllCount = 0

        override fun vibrateHardwareGamepad(
            slot: Int,
            deviceId: Int?,
            largeMotor: Int,
            smallMotor: Int,
            durationMs: Int
        ): Boolean {
            if (deviceId == null || deviceId !in hardwareSupportedDeviceIds) {
                return false
            }
            hwCalls.add(HwCall(slot, deviceId, largeMotor, smallMotor, durationMs))
            return true
        }

        override fun cancelHardwareGamepad(slot: Int, deviceId: Int?) {
            hwCancels.add(slot to deviceId)
        }

        override fun vibratePhone(amplitude: Int, durationMs: Int) {
            phoneCalls.add(PhoneCall(amplitude, durationMs))
        }

        override fun cancelPhone() {
            phoneCancelCount++
        }

        override fun cancelAll() {
            cancelAllCount++
        }
    }

    @Test
    fun hardwareDualMotorDispatchScalesByIntensityAndClampsWatchdogDuration() {
        val sink = FakeRumbleSink(hardwareSupportedDeviceIds = setOf(10))
        val controller = GamepadRumbleController(
            sink = sink,
            deviceIdProvider = { slot -> if (slot == 0) 10 else null },
            initialConfig = GamepadRumbleConfig(enabled = true, intensity = 1.0f),
            clockMs = { 0L }
        )

        // durationMs == 0 -> 350ms watchdog safety
        assertTrue(controller.apply(GamepadRumbleCommand(slot = 0, largeMotor = 200, smallMotor = 100, durationMs = 0), nowMs = 0L))
        assertEquals(HwCall(0, 10, 200, 100, 350), sink.hwCalls.last())
        assertTrue(sink.phoneCalls.isEmpty())

        // durationMs < 25ms -> clamped up to 25ms
        assertTrue(controller.apply(GamepadRumbleCommand(slot = 0, largeMotor = 180, smallMotor = 50, durationMs = 5), nowMs = 10L))
        assertEquals(HwCall(0, 10, 180, 50, 25), sink.hwCalls.last())

        // durationMs > 350ms -> clamped down to 350ms
        assertTrue(controller.apply(GamepadRumbleCommand(slot = 0, largeMotor = 255, smallMotor = 255, durationMs = 5000), nowMs = 20L))
        assertEquals(HwCall(0, 10, 255, 255, 350), sink.hwCalls.last())

        // 50% user intensity scales both motors
        controller.updateConfig(GamepadRumbleConfig(enabled = true, intensity = 0.5f))
        assertTrue(controller.apply(GamepadRumbleCommand(slot = 0, largeMotor = 200, smallMotor = 100, durationMs = 120), nowMs = 50L))
        assertEquals(HwCall(0, 10, 100, 50, 120), sink.hwCalls.last())
    }

    @Test
    fun phoneLinearMotorWeightingHandlesVirtualGamepadAndFallback() {
        // Formula: ((0.75 * large) + (0.35 * small)).roundToInt().coerceIn(0, 255) * intensity
        assertEquals(191, GamepadRumbleController.computePhoneAmplitude(255, 0, 1.0f))
        assertEquals(89, GamepadRumbleController.computePhoneAmplitude(0, 255, 1.0f))
        assertEquals(255, GamepadRumbleController.computePhoneAmplitude(255, 255, 1.0f))
        assertEquals(185, GamepadRumbleController.computePhoneAmplitude(200, 100, 1.0f))
        assertEquals(93, GamepadRumbleController.computePhoneAmplitude(200, 100, 0.5f))
        assertEquals(0, GamepadRumbleController.computePhoneAmplitude(200, 100, 0.0f))
        assertEquals(0, GamepadRumbleController.computePhoneAmplitude(0, 0, 1.0f))

        // Slot 0 = Switch Pro (deviceId 30, NO hardware vibrator); Slot 1 = Virtual Gamepad (deviceId null)
        val sink = FakeRumbleSink(hardwareSupportedDeviceIds = emptySet())
        val controller = GamepadRumbleController(
            sink = sink,
            deviceIdProvider = { slot -> if (slot == 0) 30 else null },
            initialConfig = GamepadRumbleConfig(
                enabled = true,
                intensity = 1.0f,
                phoneFallbackEnabled = true,
                virtualGamepadUsePhoneRumble = true
            ),
            clockMs = { 0L }
        )

        // Hardware controller without vibrator falls back to phone linear motor
        assertTrue(controller.apply(GamepadRumbleCommand(slot = 0, largeMotor = 200, smallMotor = 100, durationMs = 150), nowMs = 10L))
        assertEquals(PhoneCall(amplitude = 185, durationMs = 150), sink.phoneCalls.last())

        // Virtual gamepad (no deviceId) drives phone linear motor directly
        assertTrue(controller.apply(GamepadRumbleCommand(slot = 1, largeMotor = 100, smallMotor = 200, durationMs = 0), nowMs = 20L))
        // 0.75*100 + 0.35*200 = 75 + 70 = 145; durationMs 0 -> 350ms watchdog
        assertEquals(PhoneCall(amplitude = 145, durationMs = 350), sink.phoneCalls.last())

        // Disabling phone fallback stops Switch Pro from driving phone motor
        controller.updateConfig(
            GamepadRumbleConfig(
                enabled = true,
                intensity = 1.0f,
                phoneFallbackEnabled = false,
                virtualGamepadUsePhoneRumble = true
            )
        )
        val beforeCount = sink.phoneCalls.size
        assertFalse(controller.apply(GamepadRumbleCommand(slot = 0, largeMotor = 220, smallMotor = 0, durationMs = 80), nowMs = 50L))
        assertEquals(beforeCount, sink.phoneCalls.size)
    }

    @Test
    fun rapidIdenticalUpdatesAreDeduplicatedWhileInstantStopAlwaysBypassesThrottle() {
        val sink = FakeRumbleSink(hardwareSupportedDeviceIds = setOf(10))
        val controller = GamepadRumbleController(
            sink = sink,
            deviceIdProvider = { 10 },
            clockMs = { 0L }
        )

        // t=100: initial command applies
        assertTrue(controller.apply(GamepadRumbleCommand(0, 200, 50, 200), nowMs = 100L))
        assertEquals(1, sink.hwCalls.size)

        // t=105 (< 16ms) identical non-zero command -> suppressed to avoid binder spam
        assertFalse(controller.apply(GamepadRumbleCommand(0, 200, 50, 200), nowMs = 105L))
        assertEquals(1, sink.hwCalls.size)

        // t=115 (< 16ms) still suppressed
        assertFalse(controller.apply(GamepadRumbleCommand(0, 200, 50, 200), nowMs = 115L))
        assertEquals(1, sink.hwCalls.size)

        // t=116 (>= 16ms) identical keepalive refreshes watchdog cleanly
        assertTrue(controller.apply(GamepadRumbleCommand(0, 200, 50, 200), nowMs = 116L))
        assertEquals(2, sink.hwCalls.size)

        // t=118 (< 16ms) DIFFERENT motor intensity applies immediately
        assertTrue(controller.apply(GamepadRumbleCommand(0, 255, 120, 200), nowMs = 118L))
        assertEquals(3, sink.hwCalls.size)

        // t=119 (1ms later!) IMMEDIATE STOP (0, 0) MUST bypass throttle and cancel immediately
        assertTrue(controller.apply(GamepadRumbleCommand(0, 0, 0, 0), nowMs = 119L))
        assertEquals(listOf(0 to 10), sink.hwCancels)
    }

    @Test
    fun stopAllAndConfigDisableCancelMotorsImmediately() {
        val sink = FakeRumbleSink(hardwareSupportedDeviceIds = setOf(10))
        val controller = GamepadRumbleController(
            sink = sink,
            deviceIdProvider = { slot -> if (slot == 0) 10 else null },
            clockMs = { 0L }
        )

        assertTrue(controller.apply(GamepadRumbleCommand(0, 200, 100, 200), nowMs = 10L))
        assertTrue(controller.apply(GamepadRumbleCommand(1, 150, 50, 200), nowMs = 12L))

        controller.stopAll()
        assertEquals(1, sink.cancelAllCount)

        // After stopAll, identical command at t=14ms re-triggers immediately (dedup state cleared)
        assertTrue(controller.apply(GamepadRumbleCommand(0, 200, 100, 200), nowMs = 14L))
        assertEquals(2, sink.hwCalls.size)

        // Disabling rumble via config triggers immediate stopAll
        controller.updateConfig(GamepadRumbleConfig(enabled = false, intensity = 1.0f))
        assertEquals(2, sink.cancelAllCount)
    }

    @Test
    fun multiSlotPhoneCancelRespectsOtherActivePhoneSlot() {
        val sink = FakeRumbleSink(hardwareSupportedDeviceIds = emptySet())
        val controller = GamepadRumbleController(
            sink = sink,
            deviceIdProvider = { null },
            clockMs = { 0L }
        )

        assertTrue(controller.apply(GamepadRumbleCommand(0, 200, 0, 200), nowMs = 10L))
        assertTrue(controller.apply(GamepadRumbleCommand(1, 150, 0, 200), nowMs = 12L))

        // Stopping slot 0 must NOT cancel phone while slot 1 is still active on phone
        assertTrue(controller.apply(GamepadRumbleCommand(0, 0, 0, 0), nowMs = 15L))
        assertEquals(0, sink.phoneCancelCount)

        // Stopping slot 1 now cancels phone
        assertTrue(controller.apply(GamepadRumbleCommand(1, 0, 0, 0), nowMs = 16L))
        assertEquals(1, sink.phoneCancelCount)
    }
}
