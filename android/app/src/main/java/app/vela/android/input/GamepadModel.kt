package app.vela.android.input

/**
 * Shared gamepad wire constants and domain models matching `core/vela-protocol`.
 *
 * Pure Kotlin (zero Android runtime dependency) so JVM unit tests verify all wire bitmasks,
 * device profiles, trigger packing, and flag encoding directly.
 */
const val FAST_INPUT_OP_GAMEPAD_STATE: Int = 5
const val GAMEPAD_MAX_SLOTS: Int = 4
const val GAMEPAD_FLAG_SLOT_MASK: Int = 0x03
const val GAMEPAD_FLAG_RELIABLE_EDGE: Int = 0x10

/**
 * Canonical 16-bit gamepad button bitmask matching Vela's `core/vela-protocol` wire contract.
 */
object GamepadButtons {
    const val DPAD_UP: Int = 0x0001
    const val DPAD_DOWN: Int = 0x0002
    const val DPAD_LEFT: Int = 0x0004
    const val DPAD_RIGHT: Int = 0x0008
    const val START: Int = 0x0010
    const val BACK: Int = 0x0020
    const val LEFT_THUMB: Int = 0x0040
    const val RIGHT_THUMB: Int = 0x0080
    const val LEFT_SHOULDER: Int = 0x0100
    const val RIGHT_SHOULDER: Int = 0x0200
    const val GUIDE: Int = 0x0400
    const val TOUCHPAD: Int = 0x0800
    const val SOUTH: Int = 0x1000 // Xbox A / PlayStation Cross
    const val EAST: Int = 0x2000  // Xbox B / PlayStation Circle
    const val WEST: Int = 0x4000  // Xbox X / PlayStation Square
    const val NORTH: Int = 0x8000 // Xbox Y / PlayStation Triangle

    const val DPAD_MASK: Int = DPAD_UP or DPAD_DOWN or DPAD_LEFT or DPAD_RIGHT
    const val FACE_MASK: Int = SOUTH or EAST or WEST or NORTH
    const val ALL_MASK: Int = 0xFFFF
}

/**
 * Host virtual controller target emulated on the remote machine.
 *
 * Wire values match Rust `#[serde(rename_all = "snake_case")]` serialization of
 * `Xbox360` (`"xbox360"`) and `DualShock4` (`"dual_shock4"`).
 */
enum class GamepadTargetKind(val wireValue: String) {
    XBOX_360("xbox360"),
    DUALSHOCK_4("dual_shock4");

    companion object {
        fun fromWire(raw: String?): GamepadTargetKind {
            val normalized = raw?.trim()?.lowercase()?.replace('-', '_') ?: return XBOX_360
            return when (normalized) {
                "dual_shock4",
                "dualshock4",
                "dualshock_4",
                "dual_shock_4",
                "ds4",
                "ps4",
                "ps5",
                "dualsense",
                "dual_sense" -> DUALSHOCK_4
                "xbox360",
                "xbox_360",
                "xbox",
                "xinput" -> XBOX_360
                else -> XBOX_360
            }
        }
    }
}

/**
 * User preference controlling which virtual controller target Vela requests from the host.
 */
enum class GamepadEmulationMode(val prefKey: String) {
    AUTO("auto"),
    XBOX_360("xbox360"),
    DUALSHOCK_4("dual_shock4");

    companion object {
        fun fromPrefKey(prefKey: String?): GamepadEmulationMode {
            val normalized = prefKey?.trim()?.lowercase()?.replace('-', '_') ?: return AUTO
            return when (normalized) {
                "auto" -> AUTO
                "xbox360", "xbox_360", "xbox" -> XBOX_360
                "dual_shock4", "dualshock4", "dualshock_4", "ds4", "ps4", "ps5" -> DUALSHOCK_4
                else -> AUTO
            }
        }
    }
}

/**
 * Detected physical controller family based on USB/Bluetooth VID/PID and device name fallback.
 */
enum class GamepadHardwareProfile {
    XBOX,
    PLAYSTATION_DUALSENSE,
    PLAYSTATION_DUALSHOCK,
    NINTENDO_SWITCH,
    GENERIC;

    val isPlayStation: Boolean
        get() = this == PLAYSTATION_DUALSENSE || this == PLAYSTATION_DUALSHOCK

    fun defaultTargetKind(
        preferredMode: GamepadEmulationMode = GamepadEmulationMode.AUTO
    ): GamepadTargetKind = when (preferredMode) {
        GamepadEmulationMode.XBOX_360 -> GamepadTargetKind.XBOX_360
        GamepadEmulationMode.DUALSHOCK_4 -> GamepadTargetKind.DUALSHOCK_4
        GamepadEmulationMode.AUTO ->
            if (isPlayStation) GamepadTargetKind.DUALSHOCK_4 else GamepadTargetKind.XBOX_360
    }
}

/**
 * Metadata describing one connected physical hardware gamepad.
 */
data class GamepadDeviceDescriptor(
    val deviceId: Int,
    val name: String,
    val vendorId: Int,
    val productId: Int,
    val profile: GamepadHardwareProfile,
    val hasVibrator: Boolean
) {
    fun defaultTargetKind(
        preferredMode: GamepadEmulationMode = GamepadEmulationMode.AUTO
    ): GamepadTargetKind = profile.defaultTargetKind(preferredMode)

    /**
     * Slot allocation priority so genuine game controllers always claim Slot 0 (XInput Player 1)
     * ahead of ambiguous generic HID receivers (such as Android TV 2.4G air-mouse/gyro remotes
     * that advertise `SOURCE_GAMEPAD | SOURCE_JOYSTICK` under a lower Linux `deviceId`).
     *
     * - `3`: Recognized console controller family (Xbox / PlayStation / Nintendo Switch).
     * - `2`: Generic controller with hardware rumble or an explicit gamepad/controller name.
     * - `1`: Generic/ambiguous HID joystick (still works when alone, never steals P1).
     */
    fun slotPriority(): Int {
        if (profile != GamepadHardwareProfile.GENERIC) return 3
        if (hasVibrator) return 2
        val lower = name.lowercase()
        val looksLikeDedicatedController = lower.contains("gamepad") ||
            lower.contains("controller") ||
            lower.contains("joystick") ||
            lower.contains("8bitdo") ||
            lower.contains("gamesir") ||
            lower.contains("flydigi") ||
            lower.contains("backbone") ||
            lower.contains("gulikit") ||
            lower.contains("logitech") ||
            lower.contains("razer") ||
            lower.contains("stadia") ||
            lower.contains("luna") ||
            lower.contains("beitong")
        return if (looksLikeDedicatedController) 2 else 1
    }

    companion object {
        const val VENDOR_SONY: Int = 0x054C
        const val PID_DUALSENSE: Int = 0x0CE6
        const val PID_DUALSENSE_EDGE: Int = 0x0DF2
        const val PID_DUALSHOCK4_V1: Int = 0x05C4
        const val PID_DUALSHOCK4_V2: Int = 0x09CC

        const val VENDOR_NINTENDO: Int = 0x057E
        const val PID_SWITCH_PRO: Int = 0x2009
        const val PID_JOYCON_L: Int = 0x2006
        const val PID_JOYCON_R: Int = 0x2007
        const val PID_JOYCON_GRIP: Int = 0x200E

        const val VENDOR_MICROSOFT: Int = 0x045E

        fun detectProfile(vendorId: Int, productId: Int, name: String): GamepadHardwareProfile {
            val lowerName = name.lowercase()

            // Sony VID: distinguish DualSense vs DualShock 4 by PID first, then name.
            if (vendorId == VENDOR_SONY) {
                return when (productId) {
                    PID_DUALSENSE, PID_DUALSENSE_EDGE -> GamepadHardwareProfile.PLAYSTATION_DUALSENSE
                    PID_DUALSHOCK4_V1, PID_DUALSHOCK4_V2 -> GamepadHardwareProfile.PLAYSTATION_DUALSHOCK
                    else -> when {
                        lowerName.contains("dualsense") -> GamepadHardwareProfile.PLAYSTATION_DUALSENSE
                        lowerName.contains("dualshock") || lowerName.contains("wireless controller") ->
                            GamepadHardwareProfile.PLAYSTATION_DUALSHOCK
                        else -> GamepadHardwareProfile.PLAYSTATION_DUALSHOCK
                    }
                }
            }

            // Nintendo VID: Pro Controller / Joy-Con family.
            if (vendorId == VENDOR_NINTENDO) {
                return when (productId) {
                    PID_SWITCH_PRO,
                    PID_JOYCON_L,
                    PID_JOYCON_R,
                    PID_JOYCON_GRIP -> GamepadHardwareProfile.NINTENDO_SWITCH
                    else -> GamepadHardwareProfile.NINTENDO_SWITCH
                }
            }

            // Microsoft VID: Xbox controllers.
            if (vendorId == VENDOR_MICROSOFT) {
                return GamepadHardwareProfile.XBOX
            }

            // Name-based fallback for Bluetooth/HID bridges that omit or rewrite USB VID/PID.
            // Check explicit vendor/product names ("dualsense", "dualshock", "xbox", Nintendo)
            // before generic "wireless controller" because Xbox advertises "Xbox Wireless Controller"
            // and DualSense advertises "DualSense Wireless Controller", whereas DS4 BT advertises
            // plain "Wireless Controller".
            return when {
                lowerName.contains("dualsense") -> GamepadHardwareProfile.PLAYSTATION_DUALSENSE
                lowerName.contains("dualshock") -> GamepadHardwareProfile.PLAYSTATION_DUALSHOCK
                lowerName.contains("xbox") -> GamepadHardwareProfile.XBOX
                lowerName.contains("pro controller") ||
                    lowerName.contains("nintendo") ||
                    lowerName.contains("joy-con") -> GamepadHardwareProfile.NINTENDO_SWITCH
                lowerName.contains("wireless controller") ->
                    GamepadHardwareProfile.PLAYSTATION_DUALSHOCK
                else -> GamepadHardwareProfile.GENERIC
            }
        }

        fun from(
            deviceId: Int,
            name: String,
            vendorId: Int,
            productId: Int,
            hasVibrator: Boolean
        ): GamepadDeviceDescriptor = GamepadDeviceDescriptor(
            deviceId = deviceId,
            name = name,
            vendorId = vendorId,
            productId = productId,
            profile = detectProfile(vendorId = vendorId, productId = productId, name = name),
            hasVibrator = hasVibrator
        )
    }
}

/**
 * Canonical normalized state of one gamepad slot (`0..3`).
 *
 * Axis sign convention:
 * - `lx` / `rx` in `[-1f, 1f]` where `+1f` is right and `-1f` is left.
 * - `ly` / `ry` in `[-1f, 1f]` where `+1f` is UP and `-1f` is DOWN.
 * - `lt` / `rt` in `0..255`.
 */
data class GamepadSnapshot(
    val slot: Int = 0,
    val buttons: Int = 0,
    val lx: Float = 0f,
    val ly: Float = 0f,
    val rx: Float = 0f,
    val ry: Float = 0f,
    val lt: Int = 0,
    val rt: Int = 0
) {
    fun isNeutral(): Boolean =
        (buttons and GamepadButtons.ALL_MASK) == 0 &&
            lx == 0f &&
            ly == 0f &&
            rx == 0f &&
            ry == 0f &&
            lt == 0 &&
            rt == 0

    fun sanitized(): GamepadSnapshot = GamepadSnapshot(
        slot = slot.coerceIn(0, GAMEPAD_MAX_SLOTS - 1),
        buttons = buttons and GamepadButtons.ALL_MASK,
        lx = sanitizeAxis(lx),
        ly = sanitizeAxis(ly),
        rx = sanitizeAxis(rx),
        ry = sanitizeAxis(ry),
        lt = lt.coerceIn(0, 255),
        rt = rt.coerceIn(0, 255)
    )

    fun packTriggers(): Float =
        (((lt.coerceIn(0, 255) shl 8) or rt.coerceIn(0, 255))).toFloat()

    fun unpackTriggers(packed: Float): Pair<Int, Int> = Companion.unpackTriggers(packed)

    fun fastInputFlags(reliableEdge: Boolean): Int =
        (slot and GAMEPAD_FLAG_SLOT_MASK) or (if (reliableEdge) GAMEPAD_FLAG_RELIABLE_EDGE else 0)

    companion object {
        fun neutral(slot: Int = 0): GamepadSnapshot = GamepadSnapshot(
            slot = slot.coerceIn(0, GAMEPAD_MAX_SLOTS - 1)
        )

        fun unpackTriggers(packed: Float): Pair<Int, Int> {
            if (!packed.isFinite()) return 0 to 0
            val raw = packed.toInt().coerceIn(0, 0xFFFF)
            return ((raw ushr 8) and 0xFF) to (raw and 0xFF)
        }

        private fun sanitizeAxis(value: Float): Float {
            if (!value.isFinite()) return 0f
            val clamped = value.coerceIn(-1f, 1f)
            return if (clamped == 0f) 0f else clamped
        }
    }
}

/**
 * Emitted gamepad snapshot paired with its transport reliability hint.
 */
data class GamepadEmittedState(
    val snapshot: GamepadSnapshot,
    val reliableEdge: Boolean
)

/**
 * Host-to-client force-feedback command for one gamepad slot.
 */
data class GamepadRumbleCommand(
    val slot: Int,
    val largeMotor: Int,
    val smallMotor: Int,
    val durationMs: Int
) {
    val isStop: Boolean
        get() = largeMotor.coerceIn(0, 255) == 0 && smallMotor.coerceIn(0, 255) == 0

    fun sanitized(): GamepadRumbleCommand = GamepadRumbleCommand(
        slot = slot.coerceIn(0, GAMEPAD_MAX_SLOTS - 1),
        largeMotor = largeMotor.coerceIn(0, 255),
        smallMotor = smallMotor.coerceIn(0, 255),
        durationMs = durationMs.coerceAtLeast(0)
    )
}
