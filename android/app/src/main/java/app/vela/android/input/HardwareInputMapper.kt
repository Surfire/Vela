package app.vela.android.input

import android.view.KeyEvent
import android.view.MotionEvent
import app.vela.android.transport.VelaRfbClient

data class MappedHardwareKey(
    val macKeycode: Int,
    val modifiers: Int,
    val isModifierOnly: Boolean = false
)

data class CapturedPointerButtonAction(
    val button: String,
    val down: Boolean
)

/**
 * Pure Kotlin external hardware keyboard & mouse mapper (zero Android runtime dependency
 * so JVM unit tests verify all tables directly).
 *
 * Translates Android `KeyEvent.KEYCODE_*` and `KeyEvent.metaState` to Vela's ANSI macOS
 * virtual keycode + `MacModifiers` wire format, supports configurable `Ctrl <-> Cmd` remapping
 * for macOS hosts, maps keys for Mac RFB Lock-Screen typing, and explicitly refuses to intercept
 * hardware volume, power, IME language-switch, and system back buttons.
 */
object HardwareInputMapper {

    private val ignoredKeyCodes: Set<Int> = setOf(
        KeyEvent.KEYCODE_VOLUME_UP,
        KeyEvent.KEYCODE_VOLUME_DOWN,
        KeyEvent.KEYCODE_VOLUME_MUTE,
        KeyEvent.KEYCODE_POWER,
        KeyEvent.KEYCODE_BACK,
        KeyEvent.KEYCODE_LANGUAGE_SWITCH,
        KeyEvent.KEYCODE_SWITCH_CHARSET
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

    fun hasCommandOrControlModifier(metaState: Int): Boolean =
        (metaState and (KeyEvent.META_CTRL_ON or KeyEvent.META_ALT_ON or KeyEvent.META_META_ON)) != 0

    /**
     * Returns true when a hardware keyboard event should be allowed to flow into Android's IME
     * for CJK composing (e.g., user is actively composing Pinyin on a Bluetooth/USB keyboard).
     * Shortcut chords (Ctrl/Alt/Meta), Escape, Function keys, and standalone modifiers stay on
     * the direct zero-latency wire path.
     */
    fun shouldDelegateToImeForCjk(
        keyCode: Int,
        metaState: Int,
        imeComposingActive: Boolean,
        imeFocusActive: Boolean
    ): Boolean {
        if (!imeComposingActive && !imeFocusActive) return false
        if (isIgnoredSystemKey(keyCode) || isModifierKeyCode(keyCode)) return false
        if (hasCommandOrControlModifier(metaState)) return false
        if (keyCode == KeyEvent.KEYCODE_ESCAPE) return false
        if (keyCode in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12) return false
        // While composing, let arrows/space/enter/backspace/digits/letters drive the candidate bar.
        if (imeComposingActive) return true
        // When IME proxy is focused for CJK input, let letters/punctuation/space/del/enter pass to IME.
        return keyCode in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z ||
            keyCode in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 ||
            keyCode == KeyEvent.KEYCODE_SPACE ||
            keyCode == KeyEvent.KEYCODE_DEL ||
            keyCode == KeyEvent.KEYCODE_ENTER ||
            keyCode == KeyEvent.KEYCODE_COMMA ||
            keyCode == KeyEvent.KEYCODE_PERIOD ||
            keyCode == KeyEvent.KEYCODE_SEMICOLON ||
            keyCode == KeyEvent.KEYCODE_APOSTROPHE ||
            keyCode == KeyEvent.KEYCODE_SLASH ||
            keyCode == KeyEvent.KEYCODE_MINUS ||
            keyCode == KeyEvent.KEYCODE_EQUALS ||
            keyCode == KeyEvent.KEYCODE_LEFT_BRACKET ||
            keyCode == KeyEvent.KEYCODE_RIGHT_BRACKET
    }

    fun mapKeyCodeToMac(
        keyCode: Int,
        hostOs: String = "macos",
        swapCtrlAndCmd: Boolean = false
    ): Int? {
        if (keyCode in ignoredKeyCodes) return null
        val shouldSwap = swapCtrlAndCmd && !hostOs.equals("windows", ignoreCase = true)
        if (shouldSwap) {
            when (keyCode) {
                KeyEvent.KEYCODE_CTRL_LEFT -> return 55   // Mac Left Command
                KeyEvent.KEYCODE_CTRL_RIGHT -> return 54  // Mac Right Command
                KeyEvent.KEYCODE_META_LEFT -> return 59   // Mac Left Control
                KeyEvent.KEYCODE_META_RIGHT -> return 62  // Mac Right Control
            }
        }
        return keyCodeToMac[keyCode]
    }

    /**
     * Maps Android `KeyEvent.metaState` to Vela `MacModifiers` bitmask:
     * `SHIFT = 0x01`, `CONTROL = 0x02`, `OPTION = 0x04`, `COMMAND = 0x08`.
     * When [swapCtrlAndCmd] is enabled for a macOS host, Ctrl and Cmd modifiers are swapped so
     * standard Windows/Android keyboards (`Ctrl+C`, `Ctrl+V`) map cleanly to macOS `Cmd+C`, `Cmd+V`.
     */
    fun mapMetaStateToModifiers(
        metaState: Int,
        hostOs: String = "macos",
        swapCtrlAndCmd: Boolean = false
    ): Int {
        val shouldSwap = swapCtrlAndCmd && !hostOs.equals("windows", ignoreCase = true)
        var mods = 0
        if ((metaState and KeyEvent.META_SHIFT_ON) != 0) mods = mods or MacModifiers.SHIFT
        if ((metaState and KeyEvent.META_ALT_ON) != 0) mods = mods or MacModifiers.OPTION
        val ctrlOn = (metaState and KeyEvent.META_CTRL_ON) != 0
        val metaOn = (metaState and KeyEvent.META_META_ON) != 0
        if (shouldSwap) {
            if (ctrlOn) mods = mods or MacModifiers.COMMAND
            if (metaOn) mods = mods or MacModifiers.CONTROL
        } else {
            if (ctrlOn) mods = mods or MacModifiers.CONTROL
            if (metaOn) mods = mods or MacModifiers.COMMAND
        }
        return mods
    }

    /**
     * Translates a hardware keyboard event's `(keyCode, metaState)` into a Vela wire key,
     * returning `null` for volume/power/back/language-switch or unmapped keys.
     */
    fun mapHardwareKey(
        keyCode: Int,
        metaState: Int,
        hostOs: String = "macos",
        swapCtrlAndCmd: Boolean = false
    ): MappedHardwareKey? {
        if (isIgnoredSystemKey(keyCode)) return null
        val macCode = mapKeyCodeToMac(keyCode, hostOs, swapCtrlAndCmd) ?: return null
        val mods = mapMetaStateToModifiers(metaState, hostOs, swapCtrlAndCmd)
        return MappedHardwareKey(
            macKeycode = macCode,
            modifiers = mods,
            isModifierOnly = isModifierKeyCode(keyCode)
        )
    }

    /**
     * Translates a hardware keyboard event into an X11/RFB keysym for typing directly on
     * the live Mac RFB Lock-Screen overlay.
     */
    fun mapHardwareKeyToRfbKeysym(keyCode: Int, unicodeChar: Int): Int? {
        if (isIgnoredSystemKey(keyCode)) return null
        return when (keyCode) {
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> VelaRfbClient.KEYSYM_RETURN
            KeyEvent.KEYCODE_DEL -> VelaRfbClient.KEYSYM_BACKSPACE
            KeyEvent.KEYCODE_ESCAPE -> VelaRfbClient.KEYSYM_ESCAPE
            KeyEvent.KEYCODE_TAB -> 0xFF09
            KeyEvent.KEYCODE_DPAD_LEFT -> 0xFF51
            KeyEvent.KEYCODE_DPAD_UP -> 0xFF52
            KeyEvent.KEYCODE_DPAD_RIGHT -> 0xFF53
            KeyEvent.KEYCODE_DPAD_DOWN -> 0xFF54
            else -> {
                if (unicodeChar > 0) VelaRfbClient.charToKeysym(unicodeChar.toChar()) else null
            }
        }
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

    /**
     * Resolves a discrete mouse button transition inside `OnCapturedPointerListener`.
     * Android API 26+ delivers BOTH `ACTION_DOWN` + `ACTION_BUTTON_PRESS` on press and BOTH
     * `ACTION_BUTTON_RELEASE` + `ACTION_UP` on release; returning non-null ONLY for
     * `ACTION_BUTTON_PRESS` / `ACTION_BUTTON_RELEASE` prevents double-clicks and bogus Left-up
     * emissions when releasing Right/Middle buttons.
     */
    fun resolveCapturedPointerButtonAction(
        actionMasked: Int,
        actionButton: Int
    ): CapturedPointerButtonAction? {
        val down = when (actionMasked) {
            MotionEvent.ACTION_BUTTON_PRESS -> true
            MotionEvent.ACTION_BUTTON_RELEASE -> false
            else -> return null
        }
        val button = mapMouseActionButton(actionButton) ?: return null
        return CapturedPointerButtonAction(button = button, down = down)
    }

    /**
     * Sums all batched 125Hz–1000Hz relative hardware mouse deltas carried inside a Pointer-Captured
     * `MotionEvent` (`0 until historySize` plus the latest sample). Under Android Pointer Capture
     * (`InputDevice.SOURCE_MOUSE_RELATIVE`), each historical sample is an independent relative delta
     * rather than an absolute position, so reading only `(ev.x, ev.y)` would drop 50%–90% of motion.
     */
    inline fun sumCapturedPointerRelativeDelta(
        historySize: Int,
        historicalX: (Int) -> Float,
        historicalY: (Int) -> Float,
        currentX: Float,
        currentY: Float
    ): Pair<Float, Float> {
        var sumX = 0f
        var sumY = 0f
        val safeHistory = historySize.coerceAtLeast(0)
        for (h in 0 until safeHistory) {
            val hx = historicalX(h)
            val hy = historicalY(h)
            if (hx.isFinite()) sumX += hx
            if (hy.isFinite()) sumY += hy
        }
        if (currentX.isFinite()) sumX += currentX
        if (currentY.isFinite()) sumY += currentY
        return sumX to sumY
    }

    fun sumCapturedPointerRelativeDelta(ev: MotionEvent): Pair<Float, Float> =
        sumCapturedPointerRelativeDelta(
            historySize = ev.historySize,
            historicalX = { h -> ev.getHistoricalX(h) },
            historicalY = { h -> ev.getHistoricalY(h) },
            currentX = ev.x,
            currentY = ev.y
        )
}
