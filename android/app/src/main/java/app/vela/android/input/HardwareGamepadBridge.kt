package app.vela.android.input

import android.os.Build
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.roundToInt

/**
 * Tuning configuration for [HardwareGamepadBridge].
 */
data class HardwareGamepadConfig(
    val stickDeadzone: Float = DEFAULT_STICK_DEADZONE,
    val triggerDeadzone: Float = DEFAULT_TRIGGER_DEADZONE,
    val minAnalogIntervalMs: Long = DEFAULT_MIN_ANALOG_INTERVAL_MS,
    val analogAxisEpsilon: Float = DEFAULT_ANALOG_AXIS_EPSILON,
    val triggerDeltaThreshold: Int = DEFAULT_TRIGGER_DELTA_THRESHOLD,
    val swapNintendoFaceButtons: Boolean = true
) {
    fun sanitized(): HardwareGamepadConfig = copy(
        stickDeadzone = sanitizeStickDeadzone(stickDeadzone),
        triggerDeadzone = sanitizeTriggerDeadzone(triggerDeadzone),
        minAnalogIntervalMs = minAnalogIntervalMs.coerceAtLeast(0L),
        analogAxisEpsilon = if (analogAxisEpsilon.isFinite()) analogAxisEpsilon.coerceAtLeast(0f) else DEFAULT_ANALOG_AXIS_EPSILON,
        triggerDeltaThreshold = triggerDeltaThreshold.coerceAtLeast(1)
    )

    companion object {
        const val MIN_STICK_DEADZONE: Float = 0.05f
        const val MAX_STICK_DEADZONE: Float = 0.15f
        const val DEFAULT_STICK_DEADZONE: Float = 0.08f
        const val DEFAULT_TRIGGER_DEADZONE: Float = 0.03f
        const val DEFAULT_MIN_ANALOG_INTERVAL_MS: Long = 4L
        const val DEFAULT_ANALOG_AXIS_EPSILON: Float = 0.006f
        const val DEFAULT_TRIGGER_DELTA_THRESHOLD: Int = 2

        val DEFAULT: HardwareGamepadConfig = HardwareGamepadConfig()

        fun sanitizeStickDeadzone(value: Float): Float =
            if (value.isFinite()) value.coerceIn(MIN_STICK_DEADZONE, MAX_STICK_DEADZONE) else DEFAULT_STICK_DEADZONE

        fun sanitizeTriggerDeadzone(value: Float): Float =
            if (value.isFinite()) value.coerceIn(0f, 0.25f) else DEFAULT_TRIGGER_DEADZONE
    }
}

/**
 * Pure JVM-testable analog/hat motion sample extracted from Android [MotionEvent].
 */
data class GamepadMotionInput(
    val deviceId: Int,
    val axisX: Float = 0f,
    val axisY: Float = 0f,
    val axisZ: Float = 0f,
    val axisRz: Float = 0f,
    val axisRx: Float = 0f,
    val axisRy: Float = 0f,
    val hasZOrRzAxis: Boolean = true,
    val axisLTrigger: Float = 0f,
    val axisBrake: Float = 0f,
    val axisRTrigger: Float = 0f,
    val axisGas: Float = 0f,
    val hasAnalogLeftTrigger: Boolean = false,
    val hasAnalogRightTrigger: Boolean = false,
    val axisHatX: Float = 0f,
    val axisHatY: Float = 0f
)

/**
 * Result of processing a single gamepad key event.
 */
data class GamepadKeyResult(
    val consumed: Boolean,
    val emitted: GamepadEmittedState? = null
)

/**
 * Pure Kotlin hardware gamepad state machine + Android [KeyEvent]/[MotionEvent]/[InputDevice]
 * adapter supporting PS5 DualSense, DualShock 4, Xbox One/Series, Nintendo Switch Pro/Joy-Con,
 * and generic Android HID/BT controllers across 4 deterministic slots (`0..3`).
 *
 * Key guarantees:
 * - Strict source separation (`SOURCE_GAMEPAD` / `SOURCE_JOYSTICK`) so regular keyboards/mice and
 *   system volume/power keys are never intercepted.
 * - Radial stick deadzone (`0.05..0.15`, default `0.08`) with smooth edge rescaling and unit-circle
 *   clamping.
 * - D-pad bitmask cleanly ORs `KEYCODE_DPAD_*` with `AXIS_HAT_X/Y` without clobbering.
 * - Digital `L2`/`R2` triggers (Switch Pro) cleanly merge with analog `LTRIGGER`/`BRAKE` and
 *   `RTRIGGER`/`GAS` without destroying analog trigger precision on Xbox/DualSense.
 * - Button edges, digital trigger edges, and non-neutral -> neutral transitions bypass the 250Hz
 *   analog throttle and emit immediately with `reliableEdge = true`.
 * - Hot-plug disconnect always emits a zeroed neutral snapshot (`reliableEdge = true`) so no stuck
 *   buttons or sticks remain on the host.
 */
class HardwareGamepadBridge(
    initialConfig: HardwareGamepadConfig = HardwareGamepadConfig.DEFAULT,
    private val clockMs: () -> Long = { SystemClock.uptimeMillis() },
    private val onSnapshot: ((GamepadEmittedState) -> Unit)? = null
) {
    private val lock = Any()
    private var config: HardwareGamepadConfig = initialConfig.sanitized()

    private class SlotState(
        val slot: Int,
        var descriptor: GamepadDeviceDescriptor
    ) {
        var nonDpadButtons: Int = 0
        var keyDpadMask: Int = 0
        var hatDpadMask: Int = 0

        var digitalLtPressed: Boolean = false
        var digitalRtPressed: Boolean = false
        var seenAnalogLtAxis: Boolean = false
        var seenAnalogRtAxis: Boolean = false
        var analogLt: Int = 0
        var analogRt: Int = 0

        var lx: Float = 0f
        var ly: Float = 0f
        var rx: Float = 0f
        var ry: Float = 0f

        var lastEmitted: GamepadSnapshot = GamepadSnapshot.neutral(slot)
        var lastEmitTimeMs: Long = Long.MIN_VALUE

        fun currentSnapshot(): GamepadSnapshot {
            val buttons = (nonDpadButtons or keyDpadMask or hatDpadMask) and GamepadButtons.ALL_MASK
            val effectiveLt = resolveTrigger(analogLt, digitalLtPressed, seenAnalogLtAxis)
            val effectiveRt = resolveTrigger(analogRt, digitalRtPressed, seenAnalogRtAxis)
            return GamepadSnapshot(
                slot = slot,
                buttons = buttons,
                lx = lx,
                ly = ly,
                rx = rx,
                ry = ry,
                lt = effectiveLt,
                rt = effectiveRt
            )
        }

        fun resetInputs() {
            nonDpadButtons = 0
            keyDpadMask = 0
            hatDpadMask = 0
            digitalLtPressed = false
            digitalRtPressed = false
            analogLt = 0
            analogRt = 0
            lx = 0f
            ly = 0f
            rx = 0f
            ry = 0f
        }

        private fun resolveTrigger(analog: Int, digitalPressed: Boolean, hasAnalogAxis: Boolean): Int {
            if (analog > 0) return analog
            if (digitalPressed && !hasAnalogAxis) return 255
            return 0
        }
    }

    private val slots = arrayOfNulls<SlotState>(GAMEPAD_MAX_SLOTS)
    private val deviceToSlot = HashMap<Int, Int>(GAMEPAD_MAX_SLOTS)

    fun currentConfig(): HardwareGamepadConfig = synchronized(lock) { config }

    fun updateConfig(newConfig: HardwareGamepadConfig) {
        synchronized(lock) {
            config = newConfig.sanitized()
        }
    }

    fun setStickDeadzone(deadzone: Float) {
        synchronized(lock) {
            config = config.copy(stickDeadzone = HardwareGamepadConfig.sanitizeStickDeadzone(deadzone))
        }
    }

    fun setSwapNintendoFaceButtons(enabled: Boolean) {
        synchronized(lock) {
            config = config.copy(swapNintendoFaceButtons = enabled)
        }
    }

    /**
     * Registers a hardware gamepad and assigns the best slot (`0..3`).
     *
     * - If `descriptor.deviceId` is already assigned, updates its metadata and returns the same slot.
     * - If a strictly lower-priority generic device (e.g. a TV 2.4G air-mouse dongle with
     *   [GamepadDeviceDescriptor.slotPriority] == 1) occupies a lower slot (such as Slot 0 / Player 1),
     *   the higher-priority real controller preempts that slot and shifts the displaced device to the
     *   lowest free slot (emitting a reliable neutral snapshot on the displaced slot if it was active).
     * - Equal-priority controllers never preempt each other; Player 1 stays pinned to Slot 0.
     * - Returns `null` if all 4 slots are occupied by devices of equal or higher priority.
     */
    fun onDeviceAdded(descriptor: GamepadDeviceDescriptor): Int? {
        var preemptedNeutral: GamepadEmittedState? = null
        val assignedSlot = synchronized(lock) {
            val existingSlot = deviceToSlot[descriptor.deviceId]
            if (existingSlot != null) {
                slots[existingSlot]?.descriptor = descriptor
                return@synchronized existingSlot
            }

            val incomingPriority = descriptor.slotPriority()
            val preemptSlot = (0 until GAMEPAD_MAX_SLOTS).firstOrNull { idx ->
                val occupant = slots[idx]
                occupant != null && occupant.descriptor.slotPriority() < incomingPriority
            }

            if (preemptSlot != null) {
                val displaced = slots[preemptSlot]!!
                if (!displaced.lastEmitted.isNeutral()) {
                    preemptedNeutral = GamepadEmittedState(
                        snapshot = GamepadSnapshot.neutral(preemptSlot),
                        reliableEdge = true
                    )
                }
                deviceToSlot.remove(displaced.descriptor.deviceId)
                slots[preemptSlot] = SlotState(slot = preemptSlot, descriptor = descriptor)
                deviceToSlot[descriptor.deviceId] = preemptSlot

                val relocationSlot = (0 until GAMEPAD_MAX_SLOTS).firstOrNull { slots[it] == null }
                if (relocationSlot != null) {
                    slots[relocationSlot] = SlotState(slot = relocationSlot, descriptor = displaced.descriptor)
                    deviceToSlot[displaced.descriptor.deviceId] = relocationSlot
                }
                return@synchronized preemptSlot
            }

            val freeSlot = (0 until GAMEPAD_MAX_SLOTS).firstOrNull { slots[it] == null }
                ?: return@synchronized null
            slots[freeSlot] = SlotState(slot = freeSlot, descriptor = descriptor)
            deviceToSlot[descriptor.deviceId] = freeSlot
            freeSlot
        }
        preemptedNeutral?.let { onSnapshot?.invoke(it) }
        return assignedSlot
    }

    /**
     * Removes a disconnected gamepad, frees its slot, and emits a zeroed neutral snapshot with
     * `reliableEdge = true` so the remote host never retains stuck buttons or sticks.
     */
    fun onDeviceRemoved(deviceId: Int): GamepadEmittedState? {
        val emitted = synchronized(lock) {
            val slot = deviceToSlot.remove(deviceId) ?: return null
            slots[slot] = null
            GamepadEmittedState(
                snapshot = GamepadSnapshot.neutral(slot),
                reliableEdge = true
            )
        }
        onSnapshot?.invoke(emitted)
        return emitted
    }

    fun listConnectedDevices(): List<GamepadDeviceDescriptor> = synchronized(lock) {
        val out = ArrayList<GamepadDeviceDescriptor>(GAMEPAD_MAX_SLOTS)
        for (i in 0 until GAMEPAD_MAX_SLOTS) {
            slots[i]?.descriptor?.let { out.add(it) }
        }
        out
    }

    fun activeSlotForDevice(deviceId: Int): Int? = synchronized(lock) {
        deviceToSlot[deviceId]
    }

    fun descriptorForSlot(slot: Int): GamepadDeviceDescriptor? = synchronized(lock) {
        if (slot !in 0 until GAMEPAD_MAX_SLOTS) null else slots[slot]?.descriptor
    }

    fun descriptorForDevice(deviceId: Int): GamepadDeviceDescriptor? = synchronized(lock) {
        deviceToSlot[deviceId]?.let { slots[it]?.descriptor }
    }

    fun deviceIdForSlot(slot: Int): Int? = synchronized(lock) {
        if (slot !in 0 until GAMEPAD_MAX_SLOTS) null else slots[slot]?.descriptor?.deviceId
    }

    fun currentSnapshot(slot: Int): GamepadSnapshot = synchronized(lock) {
        if (slot !in 0 until GAMEPAD_MAX_SLOTS) return GamepadSnapshot.neutral(0)
        slots[slot]?.currentSnapshot() ?: GamepadSnapshot.neutral(slot)
    }

    /**
     * Resets all connected slots to neutral and emits `reliableEdge = true` for any slot whose
     * last emitted state was non-neutral (e.g., on Activity pause / focus loss).
     *
     * Pass [notifyCallback] = `false` when the caller dispatches neutral snapshots directly on a
     * specific client (e.g. during host switch or disconnect while UI input gating is armed).
     */
    fun resetAllSlots(notifyCallback: Boolean = true): List<GamepadEmittedState> {
        val emittedList = synchronized(lock) {
            val list = ArrayList<GamepadEmittedState>(GAMEPAD_MAX_SLOTS)
            for (i in 0 until GAMEPAD_MAX_SLOTS) {
                val state = slots[i] ?: continue
                state.resetInputs()
                if (!state.lastEmitted.isNeutral()) {
                    val neutral = GamepadSnapshot.neutral(i)
                    state.lastEmitted = neutral
                    state.lastEmitTimeMs = clockMs()
                    list.add(GamepadEmittedState(neutral, reliableEdge = true))
                }
            }
            list
        }
        if (notifyCallback) {
            for (item in emittedList) {
                onSnapshot?.invoke(item)
            }
        }
        return emittedList
    }

    /**
     * Pure JVM-testable key event handler.
     */
    fun handleKeyEvent(
        deviceId: Int,
        keyCode: Int,
        isDown: Boolean,
        sources: Int = InputDevice.SOURCE_GAMEPAD,
        repeatCount: Int = 0,
        nowMs: Long = clockMs(),
        fallbackDescriptor: GamepadDeviceDescriptor? = null
    ): GamepadKeyResult {
        if (!isGamepadSource(sources)) {
            return GamepadKeyResult(consumed = false)
        }
        if (isIgnoredSystemKey(keyCode)) {
            return GamepadKeyResult(consumed = false)
        }

        val emitted: GamepadEmittedState?
        val consumed: Boolean
        synchronized(lock) {
            val state = ensureSlotLocked(deviceId, fallbackDescriptor)
                ?: return GamepadKeyResult(consumed = false)

            val shouldSwapFace =
                config.swapNintendoFaceButtons && state.descriptor.profile == GamepadHardwareProfile.NINTENDO_SWITCH

            val dpadBit = mapDpadKeyToMask(keyCode)
            val buttonBit = if (dpadBit == 0) mapButtonKeyToMask(keyCode, shouldSwapFace) else 0
            val isDigitalL2 = keyCode == KeyEvent.KEYCODE_BUTTON_L2
            val isDigitalR2 = keyCode == KeyEvent.KEYCODE_BUTTON_R2

            if (dpadBit == 0 && buttonBit == 0 && !isDigitalL2 && !isDigitalR2) {
                return GamepadKeyResult(consumed = false)
            }

            consumed = true
            if (isDown && repeatCount > 0) {
                // Consume key repeat so Android UI doesn't treat held gamepad buttons as nav keys,
                // without emitting redundant wire frames.
                return GamepadKeyResult(consumed = true, emitted = null)
            }

            if (dpadBit != 0) {
                state.keyDpadMask = if (isDown) {
                    state.keyDpadMask or dpadBit
                } else {
                    state.keyDpadMask and dpadBit.inv()
                }
            } else if (buttonBit != 0) {
                state.nonDpadButtons = if (isDown) {
                    state.nonDpadButtons or buttonBit
                } else {
                    state.nonDpadButtons and buttonBit.inv()
                }
            } else if (isDigitalL2) {
                state.digitalLtPressed = isDown
            } else if (isDigitalR2) {
                state.digitalRtPressed = isDown
            }

            val forceReliableTriggerEdge = isDigitalL2 || isDigitalR2
            emitted = evaluateEmissionLocked(
                state = state,
                nowMs = nowMs,
                forceReliableEdge = forceReliableTriggerEdge
            )
        }

        if (emitted != null) {
            onSnapshot?.invoke(emitted)
        }
        return GamepadKeyResult(consumed = consumed, emitted = emitted)
    }

    /**
     * Pure JVM-testable analog stick / trigger / hat-D-pad handler.
     */
    fun handleMotionEvent(
        input: GamepadMotionInput,
        nowMs: Long = clockMs(),
        fallbackDescriptor: GamepadDeviceDescriptor? = null
    ): GamepadEmittedState? {
        val emitted = synchronized(lock) {
            val state = ensureSlotLocked(input.deviceId, fallbackDescriptor) ?: return null

            val dz = config.stickDeadzone
            val triggerDz = config.triggerDeadzone

            val (lx, ly) = applyRadialDeadzone(
                rawX = sanitizeSignedAxis(input.axisX),
                rawY = -sanitizeSignedAxis(input.axisY),
                deadzone = dz
            )

            val rawRx: Float
            val rawRy: Float
            if (!input.hasZOrRzAxis) {
                rawRx = sanitizeSignedAxis(input.axisRx)
                rawRy = -sanitizeSignedAxis(input.axisRy)
            } else if (input.axisZ != 0f || input.axisRz != 0f) {
                rawRx = sanitizeSignedAxis(input.axisZ)
                rawRy = -sanitizeSignedAxis(input.axisRz)
            } else if (input.axisRx != 0f || input.axisRy != 0f) {
                rawRx = sanitizeSignedAxis(input.axisRx)
                rawRy = -sanitizeSignedAxis(input.axisRy)
            } else {
                rawRx = 0f
                rawRy = 0f
            }

            val (rx, ry) = applyRadialDeadzone(rawX = rawRx, rawY = rawRy, deadzone = dz)

            val rawLt = maxOf(sanitizeTriggerAxis(input.axisLTrigger), sanitizeTriggerAxis(input.axisBrake))
            val rawRt = maxOf(sanitizeTriggerAxis(input.axisRTrigger), sanitizeTriggerAxis(input.axisGas))
            val mappedLt = applyTriggerDeadzone(rawLt, triggerDz)
            val mappedRt = applyTriggerDeadzone(rawRt, triggerDz)

            if (input.hasAnalogLeftTrigger || rawLt > 0f) {
                state.seenAnalogLtAxis = true
            }
            if (input.hasAnalogRightTrigger || rawRt > 0f) {
                state.seenAnalogRtAxis = true
            }

            state.lx = lx
            state.ly = ly
            state.rx = rx
            state.ry = ry
            state.analogLt = mappedLt
            state.analogRt = mappedRt
            state.hatDpadMask = hatAxesToDpadMask(input.axisHatX, input.axisHatY)

            evaluateEmissionLocked(state = state, nowMs = nowMs, forceReliableEdge = false)
        }

        if (emitted != null) {
            onSnapshot?.invoke(emitted)
        }
        return emitted
    }

    // ── Android Framework Adapters ─────────────────────────────────────────────────────────────

    /**
     * Scans connected Android [InputDevice] IDs, removes stale devices, filters out phantom TV
     * remotes (such as `virtual-search`), and registers real gamepads in descending
     * [GamepadDeviceDescriptor.slotPriority] order so genuine controllers always claim Slot 0 (P1).
     */
    fun syncConnectedDevices(
        deviceIds: IntArray = InputDevice.getDeviceIds(),
        deviceLookup: (Int) -> InputDevice? = { InputDevice.getDevice(it) }
    ) {
        val eligibleDescriptors = ArrayList<GamepadDeviceDescriptor>(deviceIds.size)
        for (id in deviceIds) {
            val device = deviceLookup(id) ?: continue
            if (!isGamepadDevice(device)) continue
            eligibleDescriptors.add(descriptorFromInputDevice(device))
        }
        syncConnectedDescriptors(eligibleDescriptors)
    }

    /**
     * Pure JVM-testable descriptor sync used by [syncConnectedDevices].
     */
    fun syncConnectedDescriptors(descriptors: List<GamepadDeviceDescriptor>) {
        val presentGamepadIds = HashSet<Int>(descriptors.size)
        for (desc in descriptors) {
            presentGamepadIds.add(desc.deviceId)
        }
        val staleIds = synchronized(lock) {
            deviceToSlot.keys.filter { it !in presentGamepadIds }
        }
        for (staleId in staleIds) {
            onDeviceRemoved(staleId)
        }
        val prioritized = descriptors.sortedWith(
            compareByDescending<GamepadDeviceDescriptor> { it.slotPriority() }
                .thenBy { it.deviceId }
        )
        for (desc in prioritized) {
            onDeviceAdded(desc)
        }
    }

    fun onInputDeviceAdded(
        deviceId: Int,
        deviceLookup: (Int) -> InputDevice? = { InputDevice.getDevice(it) }
    ): Int? {
        val device = deviceLookup(deviceId) ?: return null
        if (!isGamepadDevice(device)) return null
        return onDeviceAdded(descriptorFromInputDevice(device))
    }

    fun onInputDeviceRemoved(deviceId: Int): GamepadEmittedState? = onDeviceRemoved(deviceId)

    /**
     * Android [KeyEvent] adapter. Returns `true` when the event was consumed as a gamepad input.
     */
    fun onKeyEvent(event: KeyEvent): Boolean {
        val isDown = when (event.action) {
            KeyEvent.ACTION_DOWN -> true
            KeyEvent.ACTION_UP -> false
            else -> return false
        }
        val device = event.device
        val sources = event.source or (device?.sources ?: 0)
        if (!isGamepadSource(sources)) return false
        if (device != null && !isGamepadDevice(device)) return false

        val descriptor = device?.let { descriptorFromInputDevice(it) }
        val result = handleKeyEvent(
            deviceId = event.deviceId,
            keyCode = event.keyCode,
            isDown = isDown,
            sources = sources,
            repeatCount = event.repeatCount,
            nowMs = clockMs(),
            fallbackDescriptor = descriptor
        )
        return result.consumed
    }

    /**
     * Android [MotionEvent] adapter. Returns `true` when the event was consumed as joystick motion.
     */
    fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (event.actionMasked != MotionEvent.ACTION_MOVE) return false
        val device = event.device
        val sources = event.source or (device?.sources ?: 0)
        if (!isGamepadSource(sources)) return false
        if (device != null && !isGamepadDevice(device)) return false

        val hasZOrRz = device == null ||
            device.getMotionRange(MotionEvent.AXIS_Z) != null ||
            device.getMotionRange(MotionEvent.AXIS_RZ) != null
        val hasAnalogLt = device != null && (
            device.getMotionRange(MotionEvent.AXIS_LTRIGGER) != null ||
                device.getMotionRange(MotionEvent.AXIS_BRAKE) != null
            )
        val hasAnalogRt = device != null && (
            device.getMotionRange(MotionEvent.AXIS_RTRIGGER) != null ||
                device.getMotionRange(MotionEvent.AXIS_GAS) != null
            )

        val descriptor = device?.let { descriptorFromInputDevice(it) }
        handleMotionEvent(
            input = GamepadMotionInput(
                deviceId = event.deviceId,
                axisX = event.getAxisValue(MotionEvent.AXIS_X),
                axisY = event.getAxisValue(MotionEvent.AXIS_Y),
                axisZ = event.getAxisValue(MotionEvent.AXIS_Z),
                axisRz = event.getAxisValue(MotionEvent.AXIS_RZ),
                axisRx = event.getAxisValue(MotionEvent.AXIS_RX),
                axisRy = event.getAxisValue(MotionEvent.AXIS_RY),
                hasZOrRzAxis = hasZOrRz,
                axisLTrigger = event.getAxisValue(MotionEvent.AXIS_LTRIGGER),
                axisBrake = event.getAxisValue(MotionEvent.AXIS_BRAKE),
                axisRTrigger = event.getAxisValue(MotionEvent.AXIS_RTRIGGER),
                axisGas = event.getAxisValue(MotionEvent.AXIS_GAS),
                hasAnalogLeftTrigger = hasAnalogLt,
                hasAnalogRightTrigger = hasAnalogRt,
                axisHatX = event.getAxisValue(MotionEvent.AXIS_HAT_X),
                axisHatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
            ),
            nowMs = clockMs(),
            fallbackDescriptor = descriptor
        )
        return true
    }

    // ── Internal State Helpers ─────────────────────────────────────────────────────────────────

    private fun ensureSlotLocked(
        deviceId: Int,
        fallbackDescriptor: GamepadDeviceDescriptor?
    ): SlotState? {
        val existingSlot = deviceToSlot[deviceId]
        if (existingSlot != null) {
            return slots[existingSlot]
        }
        val descriptor = fallbackDescriptor ?: GamepadDeviceDescriptor(
            deviceId = deviceId,
            name = "Gamepad #$deviceId",
            vendorId = 0,
            productId = 0,
            profile = GamepadHardwareProfile.GENERIC,
            hasVibrator = false
        )
        val freeSlot = (0 until GAMEPAD_MAX_SLOTS).firstOrNull { slots[it] == null } ?: return null
        val created = SlotState(slot = freeSlot, descriptor = descriptor)
        slots[freeSlot] = created
        deviceToSlot[deviceId] = freeSlot
        return created
    }

    private fun evaluateEmissionLocked(
        state: SlotState,
        nowMs: Long,
        forceReliableEdge: Boolean
    ): GamepadEmittedState? {
        val candidate = state.currentSnapshot()
        val previous = state.lastEmitted

        val buttonsChanged = candidate.buttons != previous.buttons
        val becameNeutral = candidate.isNeutral() && !previous.isNeutral()
        val leftStickReturnedToZero =
            (previous.lx != 0f || previous.ly != 0f) && candidate.lx == 0f && candidate.ly == 0f
        val rightStickReturnedToZero =
            (previous.rx != 0f || previous.ry != 0f) && candidate.rx == 0f && candidate.ry == 0f
        val leftTriggerReturnedToZero = previous.lt > 0 && candidate.lt == 0
        val rightTriggerReturnedToZero = previous.rt > 0 && candidate.rt == 0
        val analogReturnedToZero = leftStickReturnedToZero ||
            rightStickReturnedToZero ||
            leftTriggerReturnedToZero ||
            rightTriggerReturnedToZero
        val triggerChangedOnDigitalEdge =
            forceReliableEdge && (candidate.lt != previous.lt || candidate.rt != previous.rt)

        if (buttonsChanged || becameNeutral || analogReturnedToZero || triggerChangedOnDigitalEdge) {
            state.lastEmitted = candidate
            state.lastEmitTimeMs = nowMs
            return GamepadEmittedState(snapshot = candidate, reliableEdge = true)
        }

        val analogDeltaExceeded =
            abs(candidate.lx - previous.lx) >= config.analogAxisEpsilon ||
                abs(candidate.ly - previous.ly) >= config.analogAxisEpsilon ||
                abs(candidate.rx - previous.rx) >= config.analogAxisEpsilon ||
                abs(candidate.ry - previous.ry) >= config.analogAxisEpsilon ||
                abs(candidate.lt - previous.lt) >= config.triggerDeltaThreshold ||
                abs(candidate.rt - previous.rt) >= config.triggerDeltaThreshold

        if (!analogDeltaExceeded) {
            return null
        }

        val elapsed = if (state.lastEmitTimeMs == Long.MIN_VALUE) {
            Long.MAX_VALUE
        } else {
            nowMs - state.lastEmitTimeMs
        }
        if (elapsed < config.minAnalogIntervalMs) {
            return null
        }

        state.lastEmitted = candidate
        state.lastEmitTimeMs = nowMs
        return GamepadEmittedState(snapshot = candidate, reliableEdge = false)
    }

    companion object {
        private const val HAT_THRESHOLD: Float = 0.5f

        /**
         * Returns `true` iff [sources] includes `SOURCE_GAMEPAD` or `SOURCE_JOYSTICK` using exact
         * bitmask equality (never `!= 0`, which would falsely match keyboards via `SOURCE_CLASS_BUTTON`).
         */
        fun isGamepadSource(sources: Int): Boolean =
            (sources and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
                (sources and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK

        fun isGamepadDevice(device: InputDevice?): Boolean {
            if (device == null) return false
            val hasJoystickAxes =
                device.getMotionRange(MotionEvent.AXIS_X, InputDevice.SOURCE_JOYSTICK) != null &&
                    device.getMotionRange(MotionEvent.AXIS_Y, InputDevice.SOURCE_JOYSTICK) != null
            return isEligibleHardwareGamepad(
                deviceId = device.id,
                isVirtual = device.isVirtual,
                sources = device.sources,
                name = device.name ?: "",
                vendorId = device.vendorId,
                productId = device.productId,
                hasJoystickAxes = hasJoystickAxes
            )
        }

        /**
         * Pure JVM-testable eligibility filter that accepts genuine physical controllers while
         * rejecting Android TV system phantom remotes (e.g. `virtual-search` uinput devices that
         * report `isVirtual == false` and `SOURCE_GAMEPAD` with `vid=0, pid=0` and zero stick axes).
         */
        fun isEligibleHardwareGamepad(
            deviceId: Int,
            isVirtual: Boolean,
            sources: Int,
            name: String,
            vendorId: Int,
            productId: Int,
            hasJoystickAxes: Boolean
        ): Boolean {
            if (deviceId < 0 || isVirtual || !isGamepadSource(sources)) return false
            val lowerName = name.trim().lowercase()
            if (lowerName == "virtual-search" ||
                lowerName.contains("virtual-search") ||
                lowerName.startsWith("virtual-") ||
                lowerName == "cec-input"
            ) {
                return false
            }
            val profile = GamepadDeviceDescriptor.detectProfile(
                vendorId = vendorId,
                productId = productId,
                name = name
            )
            if (profile != GamepadHardwareProfile.GENERIC) return true
            if (vendorId == 0 && productId == 0 && !hasJoystickAxes) return false
            return true
        }

        fun descriptorFromInputDevice(device: InputDevice): GamepadDeviceDescriptor =
            GamepadDeviceDescriptor.from(
                deviceId = device.id,
                name = device.name ?: "Gamepad",
                vendorId = device.vendorId,
                productId = device.productId,
                hasVibrator = hasHardwareVibrator(device)
            )

        fun hasHardwareVibrator(device: InputDevice): Boolean {
            return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                runCatching { device.vibratorManager.vibratorIds.isNotEmpty() }.getOrDefault(false)
            } else {
                hasLegacyDeviceVibrator(device)
            }
        }

        @Suppress("DEPRECATION")
        private fun hasLegacyDeviceVibrator(device: InputDevice): Boolean =
            runCatching { device.vibrator.hasVibrator() }.getOrDefault(false)

        /**
         * Applies a smooth circular radial deadzone with linear rescaling from `[deadzone, 1.0]`
         * onto `[0.0, 1.0]` and unit-circle clamping so diagonal stick deflection stays within
         * magnitude `1.0` with no discontinuity at the deadzone boundary.
         */
        fun applyRadialDeadzone(rawX: Float, rawY: Float, deadzone: Float): Pair<Float, Float> {
            val dz = HardwareGamepadConfig.sanitizeStickDeadzone(deadzone)
            val x = sanitizeSignedAxis(rawX)
            val y = sanitizeSignedAxis(rawY)
            val mag = hypot(x.toDouble(), y.toDouble()).toFloat()
            if (!mag.isFinite() || mag <= dz) return 0f to 0f

            val clampedMag = mag.coerceAtMost(1f)
            val rescaledMag = ((clampedMag - dz) / (1f - dz)).coerceIn(0f, 1f)
            val scale = rescaledMag / mag
            val outX = normalizeZero((x * scale).coerceIn(-1f, 1f))
            val outY = normalizeZero((y * scale).coerceIn(-1f, 1f))
            return outX to outY
        }

        fun applyTriggerDeadzone(rawTrigger: Float, deadzone: Float): Int {
            val dz = HardwareGamepadConfig.sanitizeTriggerDeadzone(deadzone)
            val value = sanitizeTriggerAxis(rawTrigger)
            if (value <= dz) return 0
            val rescaled = ((value - dz) / (1f - dz)).coerceIn(0f, 1f)
            return (rescaled * 255f).roundToInt().coerceIn(0, 255)
        }

        fun hatAxesToDpadMask(hatX: Float, hatY: Float): Int {
            var mask = 0
            if (hatX.isFinite()) {
                if (hatX <= -HAT_THRESHOLD) mask = mask or GamepadButtons.DPAD_LEFT
                else if (hatX >= HAT_THRESHOLD) mask = mask or GamepadButtons.DPAD_RIGHT
            }
            if (hatY.isFinite()) {
                if (hatY <= -HAT_THRESHOLD) mask = mask or GamepadButtons.DPAD_UP
                else if (hatY >= HAT_THRESHOLD) mask = mask or GamepadButtons.DPAD_DOWN
            }
            return mask
        }

        fun isIgnoredSystemKey(keyCode: Int): Boolean = when (keyCode) {
            KeyEvent.KEYCODE_VOLUME_UP,
            KeyEvent.KEYCODE_VOLUME_DOWN,
            KeyEvent.KEYCODE_VOLUME_MUTE,
            KeyEvent.KEYCODE_POWER -> true
            else -> false
        }

        fun mapDpadKeyToMask(keyCode: Int): Int = when (keyCode) {
            KeyEvent.KEYCODE_DPAD_UP -> GamepadButtons.DPAD_UP
            KeyEvent.KEYCODE_DPAD_DOWN -> GamepadButtons.DPAD_DOWN
            KeyEvent.KEYCODE_DPAD_LEFT -> GamepadButtons.DPAD_LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> GamepadButtons.DPAD_RIGHT
            KeyEvent.KEYCODE_DPAD_UP_LEFT -> GamepadButtons.DPAD_UP or GamepadButtons.DPAD_LEFT
            KeyEvent.KEYCODE_DPAD_UP_RIGHT -> GamepadButtons.DPAD_UP or GamepadButtons.DPAD_RIGHT
            KeyEvent.KEYCODE_DPAD_DOWN_LEFT -> GamepadButtons.DPAD_DOWN or GamepadButtons.DPAD_LEFT
            KeyEvent.KEYCODE_DPAD_DOWN_RIGHT -> GamepadButtons.DPAD_DOWN or GamepadButtons.DPAD_RIGHT
            else -> 0
        }

        fun mapButtonKeyToMask(keyCode: Int, swapNintendoFaceButtons: Boolean): Int = when (keyCode) {
            KeyEvent.KEYCODE_BUTTON_A ->
                if (swapNintendoFaceButtons) GamepadButtons.EAST else GamepadButtons.SOUTH
            KeyEvent.KEYCODE_BUTTON_B ->
                if (swapNintendoFaceButtons) GamepadButtons.SOUTH else GamepadButtons.EAST
            KeyEvent.KEYCODE_BUTTON_X ->
                if (swapNintendoFaceButtons) GamepadButtons.NORTH else GamepadButtons.WEST
            KeyEvent.KEYCODE_BUTTON_Y ->
                if (swapNintendoFaceButtons) GamepadButtons.WEST else GamepadButtons.NORTH
            KeyEvent.KEYCODE_BUTTON_L1 -> GamepadButtons.LEFT_SHOULDER
            KeyEvent.KEYCODE_BUTTON_R1 -> GamepadButtons.RIGHT_SHOULDER
            KeyEvent.KEYCODE_BUTTON_THUMBL -> GamepadButtons.LEFT_THUMB
            KeyEvent.KEYCODE_BUTTON_THUMBR -> GamepadButtons.RIGHT_THUMB
            KeyEvent.KEYCODE_BUTTON_START -> GamepadButtons.START
            KeyEvent.KEYCODE_BUTTON_SELECT,
            KeyEvent.KEYCODE_BACK -> GamepadButtons.BACK
            KeyEvent.KEYCODE_BUTTON_MODE -> GamepadButtons.GUIDE
            KeyEvent.KEYCODE_BUTTON_14 -> GamepadButtons.TOUCHPAD
            else -> 0
        }

        private fun sanitizeSignedAxis(value: Float): Float {
            if (!value.isFinite()) return 0f
            return normalizeZero(value.coerceIn(-1f, 1f))
        }

        private fun sanitizeTriggerAxis(value: Float): Float {
            if (!value.isFinite()) return 0f
            return normalizeZero(value.coerceIn(0f, 1f))
        }

        private fun normalizeZero(value: Float): Float = if (value == 0f) 0f else value
    }
}
