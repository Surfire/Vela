package app.vela.android.input

import android.view.KeyEvent
import android.view.MotionEvent

data class MappedHardwareKey(
    val macKeycode: Int,
    val modifiers: Int,
    val isModifierOnly: Boolean = false
)

/**
 * Pure Kotlin external hardware keyboard & mouse mapper (zero Android runtime dependency
 * so JVM unit tests verify all tables directly).
 *
 * Translates Android `KeyEvent.KEYCODE_*` and `KeyEvent.metaState` to Vela's ANSI macOS
 * virtual keycode + `MacModifiers` wire format, while explicitly refusing to intercept
 * hardware volume, power, and system back buttons.
 */
object HardwareInputMapper {

    private val ignoredKeyCodes: Set<Int> = setOf(
        KeyEvent.KEYCODE_VOLUME_UP,
        KeyEvent.KEYCODE_VOLUME_DOWN,
        KeyEvent.KEYCODE_VOLUME_MUTE,
        KeyEvent.KEYCODE_POWER,
        KeyEvent.KEYCODE_BACK
    )

    private val modifierKeyCodes: Map<Int, Int> = mapOf(
        KeyEvent.KEYCODE_SHIFT_LEFT to 56,
        KeyEvent.KEYCODE_SHIFT_RIGHT to 60,
        KeyEvent.KEYCODE_CTRL_LEFT to 59,
        KeyEvent.KEYCODE_CTRL_RIGHT to 62,
        KeyEvent.KEYCODE_ALT_LEFT to 58,
        KeyEvent.KEYCODE_ALT_RIGHT to 61,
        KeyEvent.KEYCODE_META_LEFT to 55,
        KeyEvent.KEYCODE_META_RIGHT to 54
    )

    private val keyCodeToMac: Map<Int, Int> = buildMap {
        // Letters A-Z (US ANSI Carbon/HIToolbox/Events.h)
        put(KeyEvent.KEYCODE_A, 0)
        put(KeyEvent.KEYCODE_S, 1)
        put(KeyEvent.KEYCODE_D, 2)
        put(KeyEvent.KEYCODE_F, 3)
        put(KeyEvent.KEYCODE_H, 4)
        put(KeyEvent.KEYCODE_G, 5)
        put(KeyEvent.KEYCODE_Z, 6)
        put(KeyEvent.KEYCODE_X, 7)
        put(KeyEvent.KEYCODE_C, 8)
        put(KeyEvent.KEYCODE_V, 9)
        put(KeyEvent.KEYCODE_B, 11)
        put(KeyEvent.KEYCODE_Q, 12)
        put(KeyEvent.KEYCODE_W, 13)
        put(KeyEvent.KEYCODE_E, 14)
        put(KeyEvent.KEYCODE_R, 15)
        put(KeyEvent.KEYCODE_Y, 16)
        put(KeyEvent.KEYCODE_T, 17)
        put(KeyEvent.KEYCODE_O, 31)
        put(KeyEvent.KEYCODE_U, 32)
        put(KeyEvent.KEYCODE_I, 34)
        put(KeyEvent.KEYCODE_P, 35)
        put(KeyEvent.KEYCODE_L, 37)
        put(KeyEvent.KEYCODE_J, 38)
        put(KeyEvent.KEYCODE_K, 40)
        put(KeyEvent.KEYCODE_N, 45)
        put(KeyEvent.KEYCODE_M, 46)

        // Numbers 0-9
        put(KeyEvent.KEYCODE_1, 18)
        put(KeyEvent.KEYCODE_2, 19)
        put(KeyEvent.KEYCODE_3, 20)
        put(KeyEvent.KEYCODE_4, 21)
        put(KeyEvent.KEYCODE_6, 22)
        put(KeyEvent.KEYCODE_5, 23)
        put(KeyEvent.KEYCODE_9, 25)
        put(KeyEvent.KEYCODE_7, 26)
        put(KeyEvent.KEYCODE_8, 28)
        put(KeyEvent.KEYCODE_0, 29)

        // Core editing & whitespace
        put(KeyEvent.KEYCODE_ENTER, 36)
        put(KeyEvent.KEYCODE_NUMPAD_ENTER, 36)
        put(KeyEvent.KEYCODE_TAB, 48)
        put(KeyEvent.KEYCODE_SPACE, 49)
        put(KeyEvent.KEYCODE_DEL, 51)
        put(KeyEvent.KEYCODE_ESCAPE, 53)
        put(KeyEvent.KEYCODE_CAPS_LOCK, 57)
        put(KeyEvent.KEYCODE_FORWARD_DEL, 117)

        // Navigation & arrows
        put(KeyEvent.KEYCODE_MOVE_HOME, 115)
        put(KeyEvent.KEYCODE_PAGE_UP, 116)
        put(KeyEvent.KEYCODE_MOVE_END, 119)
        put(KeyEvent.KEYCODE_PAGE_DOWN, 121)
        put(KeyEvent.KEYCODE_DPAD_LEFT, 123)
        put(KeyEvent.KEYCODE_DPAD_RIGHT, 124)
        put(KeyEvent.KEYCODE_DPAD_DOWN, 125)
        put(KeyEvent.KEYCODE_DPAD_UP, 126)

        // Function keys F1-F12
        put(KeyEvent.KEYCODE_F1, 122)
        put(KeyEvent.KEYCODE_F2, 120)
        put(KeyEvent.KEYCODE_F3, 99)
        put(KeyEvent.KEYCODE_F4, 118)
        put(KeyEvent.KEYCODE_F5, 96)
        put(KeyEvent.KEYCODE_F6, 97)
        put(KeyEvent.KEYCODE_F7, 98)
        put(KeyEvent.KEYCODE_F8, 100)
        put(KeyEvent.KEYCODE_F9, 101)
        put(KeyEvent.KEYCODE_F10, 109)
        put(KeyEvent.KEYCODE_F11, 103)
        put(KeyEvent.KEYCODE_F12, 111)

        // Punctuation (US ANSI)
        put(KeyEvent.KEYCODE_EQUALS, 24)
        put(KeyEvent.KEYCODE_MINUS, 27)
        put(KeyEvent.KEYCODE_RIGHT_BRACKET, 30)
        put(KeyEvent.KEYCODE_LEFT_BRACKET, 33)
        put(KeyEvent.KEYCODE_APOSTROPHE, 39)
        put(KeyEvent.KEYCODE_SEMICOLON, 41)
        put(KeyEvent.KEYCODE_BACKSLASH, 42)
        put(KeyEvent.KEYCODE_COMMA, 43)
        put(KeyEvent.KEYCODE_SLASH, 44)
        put(KeyEvent.KEYCODE_PERIOD, 47)
        put(KeyEvent.KEYCODE_GRAVE, 50)

        // Standalone modifiers
        putAll(modifierKeyCodes)
    }

    fun isIgnoredSystemKey(keyCode: Int): Boolean = keyCode in ignoredKeyCodes

    fun isModifierKeyCode(keyCode: Int): Boolean = keyCode in modifierKeyCodes

    fun mapKeyCodeToMac(keyCode: Int): Int? {
        if (keyCode in ignoredKeyCodes) return null
        return keyCodeToMac[keyCode]
    }

    /**
     * Maps Android `KeyEvent.metaState` to Vela `MacModifiers` bitmask:
     * `SHIFT = 0x01`, `CONTROL = 0x02`, `OPTION = 0x04`, `COMMAND = 0x08`.
     *
     * Respects `hostOs` (`"macos"` vs `"windows"`): both wire protocols use the unified
     * modifier bitmask (on Windows host, `CONTROL` -> Ctrl, `OPTION` -> Alt, `COMMAND` -> Win).
     */
    fun mapMetaStateToModifiers(metaState: Int, hostOs: String = "macos"): Int {
        var mods = 0
        if ((metaState and KeyEvent.META_SHIFT_ON) != 0) mods = mods or MacModifiers.SHIFT
        if ((metaState and KeyEvent.META_CTRL_ON) != 0) mods = mods or MacModifiers.CONTROL
        if ((metaState and KeyEvent.META_ALT_ON) != 0) mods = mods or MacModifiers.OPTION
        if ((metaState and KeyEvent.META_META_ON) != 0) mods = mods or MacModifiers.COMMAND
        // Keep hostOs normalization explicit for future OS-specific key remapping extensions.
        @Suppress("UNUSED_EXPRESSION")
        hostOs.equals("windows", ignoreCase = true)
        return mods
    }

    /**
     * Translates a hardware keyboard event's `(keyCode, metaState)` into a Vela wire key,
     * returning `null` for volume/power/back or unmapped keys so Android handles them natively.
     */
    fun mapHardwareKey(keyCode: Int, metaState: Int, hostOs: String = "macos"): MappedHardwareKey? {
        if (isIgnoredSystemKey(keyCode)) return null
        val macCode = keyCodeToMac[keyCode] ?: return null
        val mods = mapMetaStateToModifiers(metaState, hostOs)
        return MappedHardwareKey(
            macKeycode = macCode,
            modifiers = mods,
            isModifierOnly = isModifierKeyCode(keyCode)
        )
    }

    /**
     * Maps Android `MotionEvent.actionButton` to Vela `MouseButton` wire string.
     */
    fun mapMouseActionButton(actionButton: Int): String? = when (actionButton) {
        MotionEvent.BUTTON_PRIMARY -> "Left"
        MotionEvent.BUTTON_SECONDARY -> "Right"
        MotionEvent.BUTTON_TERTIARY -> "Middle"
        else -> null
    }
}
