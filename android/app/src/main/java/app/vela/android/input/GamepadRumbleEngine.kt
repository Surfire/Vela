package app.vela.android.input

import android.content.Context
import android.os.Build
import android.os.CombinedVibration
import android.os.SystemClock
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.InputDevice
import kotlin.math.roundToInt

/**
 * User-configurable rumble settings for both hardware gamepads and phone linear-motor fallback.
 */
data class GamepadRumbleConfig(
    val enabled: Boolean = true,
    val intensity: Float = 1.0f,
    val phoneFallbackEnabled: Boolean = true,
    val virtualGamepadUsePhoneRumble: Boolean = true
) {
    fun sanitized(): GamepadRumbleConfig = copy(
        intensity = if (intensity.isFinite()) intensity.coerceIn(0f, 1f) else 1f
    )

    companion object {
        val DEFAULT: GamepadRumbleConfig = GamepadRumbleConfig()
    }
}

/**
 * Platform abstraction allowing pure JVM unit testing of [GamepadRumbleController] without
 * requiring Robolectric or physical vibrator hardware.
 */
interface RumbleSink {
    /**
     * Drives the hardware gamepad vibrator(s) for [slot]/[deviceId].
     * Returns `true` if the hardware gamepad accepted the rumble command, or `false` if the
     * device has no usable vibrator (allowing optional phone linear-motor fallback).
     */
    fun vibrateHardwareGamepad(
        slot: Int,
        deviceId: Int?,
        largeMotor: Int,
        smallMotor: Int,
        durationMs: Int
    ): Boolean

    fun cancelHardwareGamepad(slot: Int, deviceId: Int?)

    fun vibratePhone(amplitude: Int, durationMs: Int)

    fun cancelPhone()

    fun cancelAll()
}

/**
 * Pure JVM-testable rumble state machine handling:
 * - Intensity scaling (`0.0..1.0`)
 * - Hardware dual-motor dispatch + optional phone linear-motor fallback (`0.75 * large + 0.35 * small`)
 * - Watchdog duration clamping (`25ms..350ms`; `durationMs == 0` -> `350ms` auto-stop safety)
 * - Immediate unthrottled stop (`largeMotor == 0 && smallMotor == 0`)
 * - Deduplication of rapid identical non-zero commands (`< 16ms`) to avoid Android binder spam
 * - Global `stopAll()` for Activity pause/stop/disconnect safety
 */
class GamepadRumbleController(
    private val sink: RumbleSink,
    private val deviceIdProvider: (slot: Int) -> Int? = { null },
    initialConfig: GamepadRumbleConfig = GamepadRumbleConfig.DEFAULT,
    private val clockMs: () -> Long = { SystemClock.uptimeMillis() }
) {
    private val lock = Any()
    private var config: GamepadRumbleConfig = initialConfig.sanitized()

    private class SlotRumbleState {
        var lastLarge: Int = 0
        var lastSmall: Int = 0
        var lastAppliedMs: Long = Long.MIN_VALUE
        var activeDeviceId: Int? = null
        var activeOnPhone: Boolean = false

        fun clear() {
            lastLarge = 0
            lastSmall = 0
            lastAppliedMs = Long.MIN_VALUE
            activeDeviceId = null
            activeOnPhone = false
        }
    }

    private val slotStates = Array(GAMEPAD_MAX_SLOTS) { SlotRumbleState() }

    fun currentConfig(): GamepadRumbleConfig = synchronized(lock) { config }

    fun updateConfig(newConfig: GamepadRumbleConfig) {
        val shouldStop = synchronized(lock) {
            config = newConfig.sanitized()
            !config.enabled || config.intensity <= 0f
        }
        if (shouldStop) {
            stopAll()
        }
    }

    /**
     * Applies one host-to-client [GamepadRumbleCommand].
     * Returns `true` if a vibrator call or cancel was dispatched to [sink], `false` if suppressed
     * (disabled or deduplicated rapid identical command).
     */
    fun apply(command: GamepadRumbleCommand, nowMs: Long = clockMs()): Boolean {
        val sanitized = command.sanitized()
        val slot = sanitized.slot
        val deviceId = deviceIdProvider(slot)

        synchronized(lock) {
            val state = slotStates[slot]

            // Immediate stop ALWAYS bypasses throttling and cancels both hardware and phone motors.
            if (sanitized.isStop || !config.enabled || config.intensity <= 0f) {
                val previousDeviceId = state.activeDeviceId ?: deviceId
                val wasOnPhone = state.activeOnPhone
                state.clear()
                if (previousDeviceId != null) {
                    sink.cancelHardwareGamepad(slot, previousDeviceId)
                }
                if (wasOnPhone || previousDeviceId == null) {
                    if (!anyOtherSlotUsingPhoneLocked(slot)) {
                        sink.cancelPhone()
                    }
                }
                return true
            }

            val scaledLarge = scaleMotor(sanitized.largeMotor, config.intensity)
            val scaledSmall = scaleMotor(sanitized.smallMotor, config.intensity)
            if (scaledLarge == 0 && scaledSmall == 0) {
                val previousDeviceId = state.activeDeviceId ?: deviceId
                val wasOnPhone = state.activeOnPhone
                state.clear()
                if (previousDeviceId != null) {
                    sink.cancelHardwareGamepad(slot, previousDeviceId)
                }
                if (wasOnPhone && !anyOtherSlotUsingPhoneLocked(slot)) {
                    sink.cancelPhone()
                }
                return true
            }

            // Deduplicate rapid identical non-zero updates (< 16ms) to avoid binder spam.
            val elapsed = if (state.lastAppliedMs == Long.MIN_VALUE) {
                Long.MAX_VALUE
            } else {
                nowMs - state.lastAppliedMs
            }
            if (
                scaledLarge == state.lastLarge &&
                scaledSmall == state.lastSmall &&
                deviceId == state.activeDeviceId &&
                elapsed < DEDUP_INTERVAL_MS
            ) {
                return false
            }

            val clampedDuration = clampDurationMs(sanitized.durationMs)
            val handledByHardware = if (deviceId != null) {
                sink.vibrateHardwareGamepad(
                    slot = slot,
                    deviceId = deviceId,
                    largeMotor = scaledLarge,
                    smallMotor = scaledSmall,
                    durationMs = clampedDuration
                )
            } else {
                false
            }

            if (handledByHardware) {
                val wasOnPhone = state.activeOnPhone
                state.lastLarge = scaledLarge
                state.lastSmall = scaledSmall
                state.lastAppliedMs = nowMs
                state.activeDeviceId = deviceId
                state.activeOnPhone = false
                if (wasOnPhone && !anyOtherSlotUsingPhoneLocked(slot)) {
                    sink.cancelPhone()
                }
                return true
            }

            val allowPhone = if (deviceId != null) {
                config.phoneFallbackEnabled
            } else {
                config.virtualGamepadUsePhoneRumble
            }
            if (!allowPhone) {
                state.lastLarge = scaledLarge
                state.lastSmall = scaledSmall
                state.lastAppliedMs = nowMs
                state.activeDeviceId = deviceId
                state.activeOnPhone = false
                return false
            }

            val phoneAmplitude = computePhoneAmplitude(
                largeMotor = sanitized.largeMotor,
                smallMotor = sanitized.smallMotor,
                intensity = config.intensity
            )
            if (phoneAmplitude <= 0) {
                if (state.activeOnPhone) {
                    state.activeOnPhone = false
                    if (!anyOtherSlotUsingPhoneLocked(slot)) {
                        sink.cancelPhone()
                    }
                }
                return false
            }

            sink.vibratePhone(amplitude = phoneAmplitude, durationMs = clampedDuration)
            state.lastLarge = scaledLarge
            state.lastSmall = scaledSmall
            state.lastAppliedMs = nowMs
            state.activeDeviceId = deviceId
            state.activeOnPhone = true
            return true
        }
    }

    /**
     * Immediately cancels all hardware and phone vibrators (call on Activity pause/stop or
     * session disconnect).
     */
    fun stopAll() {
        synchronized(lock) {
            for (state in slotStates) {
                state.clear()
            }
            sink.cancelAll()
        }
    }

    private fun anyOtherSlotUsingPhoneLocked(excludedSlot: Int): Boolean {
        for (i in slotStates.indices) {
            if (i != excludedSlot && slotStates[i].activeOnPhone) return true
        }
        return false
    }

    companion object {
        const val MIN_DURATION_MS: Int = 25
        const val MAX_WATCHDOG_DURATION_MS: Int = 350
        const val DEDUP_INTERVAL_MS: Long = 16L

        /**
         * Clamps duration to `[25ms, 350ms]`. If `durationMs <= 0` (continuous host rumble),
         * enforces the `350ms` watchdog so motors auto-stop if the host disconnects mid-rumble.
         */
        fun clampDurationMs(durationMs: Int): Int {
            if (durationMs <= 0) return MAX_WATCHDOG_DURATION_MS
            return durationMs.coerceIn(MIN_DURATION_MS, MAX_WATCHDOG_DURATION_MS)
        }

        /**
         * Computes phone linear-motor amplitude using weighted dual-motor mix
         * `((0.75 * largeMotor) + (0.35 * smallMotor)).roundToInt().coerceIn(0, 255)`
         * scaled by user [intensity] (`0.0..1.0`).
         */
        fun computePhoneAmplitude(
            largeMotor: Int,
            smallMotor: Int,
            intensity: Float = 1.0f
        ): Int {
            val large = largeMotor.coerceIn(0, 255)
            val small = smallMotor.coerceIn(0, 255)
            val clampedIntensity = if (intensity.isFinite()) intensity.coerceIn(0f, 1f) else 1f
            if ((large == 0 && small == 0) || clampedIntensity <= 0f) return 0

            val weighted = ((0.75f * large) + (0.35f * small)).roundToInt().coerceIn(0, 255)
            return (weighted * clampedIntensity).roundToInt().coerceIn(0, 255)
        }

        fun scaleMotor(rawMotor: Int, intensity: Float): Int {
            val motor = rawMotor.coerceIn(0, 255)
            val clampedIntensity = if (intensity.isFinite()) intensity.coerceIn(0f, 1f) else 1f
            if (motor == 0 || clampedIntensity <= 0f) return 0
            return (motor * clampedIntensity).roundToInt().coerceIn(0, 255)
        }
    }
}

/**
 * Real Android [RumbleSink] using:
 * - API 31+ `InputDevice.getVibratorManager()` + `CombinedVibration.startParallel()` for true
 *   dual-motor hardware gamepad rumble (`motor 0 = large`, `motor 1 = small`).
 * - API 29-30 legacy `InputDevice.vibrator` fallback.
 * - `VibratorManager` (API 31+) / `Vibrator` (API 29-30) `VibrationEffect.createOneShot` for
 *   phone linear-motor rumble.
 */
class AndroidGamepadRumbleSink(
    context: Context,
    private val inputDeviceLookup: (Int) -> InputDevice? = { InputDevice.getDevice(it) }
) : RumbleSink {
    private val appContext: Context = context.applicationContext
    private val touchedDeviceIds = HashSet<Int>(GAMEPAD_MAX_SLOTS)

    private val phoneVibrator: Vibrator? by lazy {
        resolvePhoneVibrator(appContext)
    }

    override fun vibrateHardwareGamepad(
        slot: Int,
        deviceId: Int?,
        largeMotor: Int,
        smallMotor: Int,
        durationMs: Int
    ): Boolean {
        val id = deviceId ?: return false
        val device = runCatching { inputDeviceLookup(id) }.getOrNull() ?: return false
        val dur = durationMs.coerceAtLeast(1).toLong()
        val large = largeMotor.coerceIn(0, 255)
        val small = smallMotor.coerceIn(0, 255)
        if (large == 0 && small == 0) {
            cancelHardwareGamepad(slot, id)
            return true
        }

        val handled = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            vibrateHardwareApi31(device, large, small, dur)
        } else {
            vibrateHardwareLegacy(device, large, small, dur)
        }
        if (handled) {
            touchedDeviceIds.add(id)
        }
        return handled
    }

    override fun cancelHardwareGamepad(slot: Int, deviceId: Int?) {
        val id = deviceId ?: return
        val device = runCatching { inputDeviceLookup(id) }.getOrNull() ?: return
        cancelDeviceVibrator(device)
    }

    override fun vibratePhone(amplitude: Int, durationMs: Int) {
        val amp = amplitude.coerceIn(0, 255)
        if (amp <= 0) {
            cancelPhone()
            return
        }
        val vibrator = phoneVibrator ?: return
        runCatching {
            if (vibrator.hasVibrator()) {
                val effect = VibrationEffect.createOneShot(durationMs.coerceAtLeast(1).toLong(), amp)
                vibrator.vibrate(effect)
            }
        }
    }

    override fun cancelPhone() {
        val vibrator = phoneVibrator ?: return
        runCatching { vibrator.cancel() }
    }

    override fun cancelAll() {
        val ids = touchedDeviceIds.toList()
        touchedDeviceIds.clear()
        for (id in ids) {
            val device = runCatching { inputDeviceLookup(id) }.getOrNull() ?: continue
            cancelDeviceVibrator(device)
        }
        cancelPhone()
    }

    private fun vibrateHardwareApi31(
        device: InputDevice,
        largeMotor: Int,
        smallMotor: Int,
        durationMs: Long
    ): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return false
        return runCatching {
            val manager = device.vibratorManager
            val ids = manager.vibratorIds
            if (ids.isEmpty()) return false

            val combination = CombinedVibration.startParallel()
            if (ids.size >= 2) {
                if (largeMotor > 0) {
                    combination.addVibrator(
                        ids[0],
                        VibrationEffect.createOneShot(durationMs, largeMotor.coerceIn(1, 255))
                    )
                }
                if (smallMotor > 0) {
                    combination.addVibrator(
                        ids[1],
                        VibrationEffect.createOneShot(durationMs, smallMotor.coerceIn(1, 255))
                    )
                }
            } else {
                val amp = maxOf(largeMotor, smallMotor).coerceIn(1, 255)
                combination.addVibrator(
                    ids[0],
                    VibrationEffect.createOneShot(durationMs, amp)
                )
            }
            manager.vibrate(combination.combine())
            true
        }.getOrDefault(false)
    }

    @Suppress("DEPRECATION")
    private fun vibrateHardwareLegacy(
        device: InputDevice,
        largeMotor: Int,
        smallMotor: Int,
        durationMs: Long
    ): Boolean = runCatching {
        val vibrator = device.vibrator
        if (!vibrator.hasVibrator()) return false
        val amp = maxOf(largeMotor, smallMotor).coerceIn(1, 255)
        vibrator.vibrate(VibrationEffect.createOneShot(durationMs, amp))
        true
    }.getOrDefault(false)

    private fun cancelDeviceVibrator(device: InputDevice) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            runCatching { device.vibratorManager.cancel() }
        } else {
            cancelLegacyDeviceVibrator(device)
        }
    }

    @Suppress("DEPRECATION")
    private fun cancelLegacyDeviceVibrator(device: InputDevice) {
        runCatching { device.vibrator.cancel() }
    }

    companion object {
        private fun resolvePhoneVibrator(context: Context): Vibrator? {
            return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                runCatching {
                    context.getSystemService(VibratorManager::class.java)?.defaultVibrator
                }.getOrNull()
            } else {
                resolveLegacyPhoneVibrator(context)
            }
        }

        @Suppress("DEPRECATION")
        private fun resolveLegacyPhoneVibrator(context: Context): Vibrator? = runCatching {
            context.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        }.getOrNull()
    }
}

/**
 * High-level Android entrypoint combining [AndroidGamepadRumbleSink] and [GamepadRumbleController].
 */
class GamepadRumbleEngine(
    context: Context,
    deviceIdProvider: (slot: Int) -> Int? = { null },
    initialConfig: GamepadRumbleConfig = GamepadRumbleConfig.DEFAULT
) {
    private val controller = GamepadRumbleController(
        sink = AndroidGamepadRumbleSink(context),
        deviceIdProvider = deviceIdProvider,
        initialConfig = initialConfig
    )

    fun currentConfig(): GamepadRumbleConfig = controller.currentConfig()

    fun updateConfig(config: GamepadRumbleConfig) = controller.updateConfig(config)

    fun apply(command: GamepadRumbleCommand): Boolean = controller.apply(command)

    fun stopAll() = controller.stopAll()
}
