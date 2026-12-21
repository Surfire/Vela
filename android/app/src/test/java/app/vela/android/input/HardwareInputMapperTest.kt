package app.vela.android.input

import android.view.KeyEvent
import android.view.MotionEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HardwareInputMapperTest {

    @Test
    fun lettersAndDigitsMatchMacKeyCatalog() {
        val letterKeyCodes = listOf(
            'A' to KeyEvent.KEYCODE_A, 'B' to KeyEvent.KEYCODE_B, 'C' to KeyEvent.KEYCODE_C,
            'D' to KeyEvent.KEYCODE_D, 'E' to KeyEvent.KEYCODE_E, 'F' to KeyEvent.KEYCODE_F,
            'G' to KeyEvent.KEYCODE_G, 'H' to KeyEvent.KEYCODE_H, 'I' to KeyEvent.KEYCODE_I,
            'J' to KeyEvent.KEYCODE_J, 'K' to KeyEvent.KEYCODE_K, 'L' to KeyEvent.KEYCODE_L,
            'M' to KeyEvent.KEYCODE_M, 'N' to KeyEvent.KEYCODE_N, 'O' to KeyEvent.KEYCODE_O,
            'P' to KeyEvent.KEYCODE_P, 'Q' to KeyEvent.KEYCODE_Q, 'R' to KeyEvent.KEYCODE_R,
            'S' to KeyEvent.KEYCODE_S, 'T' to KeyEvent.KEYCODE_T, 'U' to KeyEvent.KEYCODE_U,
            'V' to KeyEvent.KEYCODE_V, 'W' to KeyEvent.KEYCODE_W, 'X' to KeyEvent.KEYCODE_X,
            'Y' to KeyEvent.KEYCODE_Y, 'Z' to KeyEvent.KEYCODE_Z
        )
        for ((ch, androidKey) in letterKeyCodes) {
            val expected = MacKeyCatalog.findByLabel(ch.toString())!!.macKeycode
            assertEquals("Letter $ch", expected, HardwareInputMapper.mapKeyCodeToMac(androidKey))
        }

        val digitKeyCodes = listOf(
            '0' to KeyEvent.KEYCODE_0, '1' to KeyEvent.KEYCODE_1, '2' to KeyEvent.KEYCODE_2,
            '3' to KeyEvent.KEYCODE_3, '4' to KeyEvent.KEYCODE_4, '5' to KeyEvent.KEYCODE_5,
            '6' to KeyEvent.KEYCODE_6, '7' to KeyEvent.KEYCODE_7, '8' to KeyEvent.KEYCODE_8,
            '9' to KeyEvent.KEYCODE_9
        )
        for ((ch, androidKey) in digitKeyCodes) {
            val expected = MacKeyCatalog.findByLabel(ch.toString())!!.macKeycode
            assertEquals("Digit $ch", expected, HardwareInputMapper.mapKeyCodeToMac(androidKey))
        }
    }

    @Test
    fun specialNavigationFunctionAndPunctuationKeysMapAccurately() {
        assertEquals(36, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_ENTER))
        assertEquals(36, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_NUMPAD_ENTER))
        assertEquals(51, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_DEL))
        assertEquals(117, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_FORWARD_DEL))
        assertEquals(48, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_TAB))
        assertEquals(53, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_ESCAPE))
        assertEquals(49, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_SPACE))

        assertEquals(123, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_DPAD_LEFT))
        assertEquals(124, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_DPAD_RIGHT))
        assertEquals(125, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_DPAD_DOWN))
        assertEquals(126, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_DPAD_UP))
        assertEquals(115, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_MOVE_HOME))
        assertEquals(119, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_MOVE_END))
        assertEquals(116, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_PAGE_UP))
        assertEquals(121, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_PAGE_DOWN))

        val fKeys = listOf(
            "F1" to KeyEvent.KEYCODE_F1, "F2" to KeyEvent.KEYCODE_F2,
            "F3" to KeyEvent.KEYCODE_F3, "F4" to KeyEvent.KEYCODE_F4,
            "F5" to KeyEvent.KEYCODE_F5, "F6" to KeyEvent.KEYCODE_F6,
            "F7" to KeyEvent.KEYCODE_F7, "F8" to KeyEvent.KEYCODE_F8,
            "F9" to KeyEvent.KEYCODE_F9, "F10" to KeyEvent.KEYCODE_F10,
            "F11" to KeyEvent.KEYCODE_F11, "F12" to KeyEvent.KEYCODE_F12
        )
        for ((label, androidKey) in fKeys) {
            val expected = MacKeyCatalog.findByLabel(label)!!.macKeycode
            assertEquals(label, expected, HardwareInputMapper.mapKeyCodeToMac(androidKey))
        }

        // Punctuation
        assertEquals(27, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_MINUS))
        assertEquals(24, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_EQUALS))
        assertEquals(33, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_LEFT_BRACKET))
        assertEquals(30, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_RIGHT_BRACKET))
        assertEquals(41, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_SEMICOLON))
        assertEquals(39, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_APOSTROPHE))
        assertEquals(43, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_COMMA))
        assertEquals(47, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_PERIOD))
        assertEquals(44, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_SLASH))
        assertEquals(42, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_BACKSLASH))
        assertEquals(50, HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_GRAVE))
    }

    @Test
    fun modifiersMapCleanlyAndStandaloneModifierFlagIsSet() {
        val allMeta = KeyEvent.META_SHIFT_ON or KeyEvent.META_CTRL_ON or KeyEvent.META_ALT_ON or KeyEvent.META_META_ON
        val expectedAll = MacModifiers.SHIFT or MacModifiers.CONTROL or MacModifiers.OPTION or MacModifiers.COMMAND
        assertEquals(expectedAll, HardwareInputMapper.mapMetaStateToModifiers(allMeta, "macos"))
        assertEquals(expectedAll, HardwareInputMapper.mapMetaStateToModifiers(allMeta, "windows"))

        val cmdShiftP = HardwareInputMapper.mapHardwareKey(
            KeyEvent.KEYCODE_P,
            KeyEvent.META_META_ON or KeyEvent.META_SHIFT_ON,
            "macos"
        )
        assertNotNull(cmdShiftP)
        assertEquals(35, cmdShiftP!!.macKeycode)
        assertEquals(MacModifiers.COMMAND or MacModifiers.SHIFT, cmdShiftP.modifiers)
        assertFalse(cmdShiftP.isModifierOnly)

        val leftCtrl = HardwareInputMapper.mapHardwareKey(
            KeyEvent.KEYCODE_CTRL_LEFT,
            KeyEvent.META_CTRL_ON,
            "macos"
        )
        assertNotNull(leftCtrl)
        assertTrue(leftCtrl!!.isModifierOnly)
    }

    @Test
    fun volumePowerAndBackKeysAreNeverIntercepted() {
        assertNull(HardwareInputMapper.mapHardwareKey(KeyEvent.KEYCODE_VOLUME_UP, 0, "macos"))
        assertNull(HardwareInputMapper.mapHardwareKey(KeyEvent.KEYCODE_VOLUME_DOWN, 0, "macos"))
        assertNull(HardwareInputMapper.mapHardwareKey(KeyEvent.KEYCODE_VOLUME_MUTE, 0, "macos"))
        assertNull(HardwareInputMapper.mapHardwareKey(KeyEvent.KEYCODE_POWER, 0, "macos"))
        assertNull(HardwareInputMapper.mapHardwareKey(KeyEvent.KEYCODE_BACK, 0, "macos"))

        // Physical Escape IS intercepted and mapped to Mac Esc (53)
        val esc = HardwareInputMapper.mapHardwareKey(KeyEvent.KEYCODE_ESCAPE, 0, "macos")
        assertNotNull(esc)
        assertEquals(53, esc!!.macKeycode)
    }

    @Test
    fun mouseActionButtonsMapToVelaWireNames() {
        assertEquals("Left", HardwareInputMapper.mapMouseActionButton(MotionEvent.BUTTON_PRIMARY))
        assertEquals("Right", HardwareInputMapper.mapMouseActionButton(MotionEvent.BUTTON_SECONDARY))
        assertEquals("Middle", HardwareInputMapper.mapMouseActionButton(MotionEvent.BUTTON_TERTIARY))
        assertNull(HardwareInputMapper.mapMouseActionButton(0))
    }

    @Test
    fun swapCtrlAndCmdRemapsForMacOsButNotWindows() {
        val macCtrlC = HardwareInputMapper.mapHardwareKey(
            KeyEvent.KEYCODE_C,
            KeyEvent.META_CTRL_ON,
            hostOs = "macos",
            swapCtrlAndCmd = true
        )!!
        assertEquals(8, macCtrlC.macKeycode)
        assertEquals(MacModifiers.COMMAND, macCtrlC.modifiers)

        val macMetaKey = HardwareInputMapper.mapHardwareKey(
            KeyEvent.KEYCODE_META_LEFT,
            KeyEvent.META_META_ON,
            hostOs = "macos",
            swapCtrlAndCmd = true
        )!!
        assertEquals(59, macMetaKey.macKeycode)
        assertEquals(MacModifiers.CONTROL, macMetaKey.modifiers)

        val winCtrlC = HardwareInputMapper.mapHardwareKey(
            KeyEvent.KEYCODE_C,
            KeyEvent.META_CTRL_ON,
            hostOs = "windows",
            swapCtrlAndCmd = true
        )!!
        assertEquals(MacModifiers.CONTROL, winCtrlC.modifiers)
    }

    @Test
    fun cjkImeDelegationAndRfbLockScreenMappingWorkCleanly() {
        assertTrue(
            HardwareInputMapper.shouldDelegateToImeForCjk(
                keyCode = KeyEvent.KEYCODE_A,
                metaState = 0,
                imeComposingActive = true,
                imeFocusActive = false
            )
        )
        assertFalse(
            HardwareInputMapper.shouldDelegateToImeForCjk(
                keyCode = KeyEvent.KEYCODE_C,
                metaState = KeyEvent.META_CTRL_ON,
                imeComposingActive = true,
                imeFocusActive = true
            )
        )
        assertFalse(
            HardwareInputMapper.shouldDelegateToImeForCjk(
                keyCode = KeyEvent.KEYCODE_ESCAPE,
                metaState = 0,
                imeComposingActive = true,
                imeFocusActive = true
            )
        )
        assertEquals(0xFF0D, HardwareInputMapper.mapHardwareKeyToRfbKeysym(KeyEvent.KEYCODE_ENTER, 0))
        assertEquals(0xFF08, HardwareInputMapper.mapHardwareKeyToRfbKeysym(KeyEvent.KEYCODE_DEL, 0))
        assertEquals('a'.code, HardwareInputMapper.mapHardwareKeyToRfbKeysym(KeyEvent.KEYCODE_A, 'a'.code))
        assertNull(HardwareInputMapper.mapHardwareKeyToRfbKeysym(KeyEvent.KEYCODE_VOLUME_UP, 0))
    }

    @Test
    fun capturedPointerResolvesOnlyButtonPressAndReleaseIgnoringActionDownUpDuplicates() {
        assertEquals(
            CapturedPointerButtonAction("Left", down = true),
            HardwareInputMapper.resolveCapturedPointerButtonAction(
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.BUTTON_PRIMARY
            )
        )
        assertEquals(
            CapturedPointerButtonAction("Right", down = false),
            HardwareInputMapper.resolveCapturedPointerButtonAction(
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.BUTTON_SECONDARY
            )
        )
        assertEquals(
            CapturedPointerButtonAction("Middle", down = true),
            HardwareInputMapper.resolveCapturedPointerButtonAction(
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.BUTTON_TERTIARY
            )
        )
        // ACTION_DOWN / ACTION_UP must return null so captured clicks never fire twice or emit bogus Left-up
        assertNull(
            HardwareInputMapper.resolveCapturedPointerButtonAction(
                MotionEvent.ACTION_DOWN,
                MotionEvent.BUTTON_PRIMARY
            )
        )
        assertNull(
            HardwareInputMapper.resolveCapturedPointerButtonAction(
                MotionEvent.ACTION_UP,
                0
            )
        )
    }

    @Test
    fun sumCapturedPointerRelativeDeltaAccumulatesAllHistoricalSamplesPlusCurrentSampleWithZeroLoss() {
        val histX = floatArrayOf(3.5f, -1.25f, 8.0f, 4.75f)
        val histY = floatArrayOf(-2.0f, 5.5f, -0.5f, 3.0f)
        val (dx, dy) = HardwareInputMapper.sumCapturedPointerRelativeDelta(
            historySize = 4,
            historicalX = { idx -> histX[idx] },
            historicalY = { idx -> histY[idx] },
            currentX = 6.0f,
            currentY = -1.5f
        )
        // 3.5 - 1.25 + 8.0 + 4.75 + 6.0 = 21.0
        // -2.0 + 5.5 - 0.5 + 3.0 - 1.5 = 4.5
        assertEquals(21.0f, dx, 1e-5f)
        assertEquals(4.5f, dy, 1e-5f)

        // Single-sample unbatched report (historySize = 0) passes through unchanged
        val (singleDx, singleDy) = HardwareInputMapper.sumCapturedPointerRelativeDelta(
            historySize = 0,
            historicalX = { error("must not access empty history") },
            historicalY = { error("must not access empty history") },
            currentX = -4.25f,
            currentY = 9.5f
        )
        assertEquals(-4.25f, singleDx, 1e-5f)
        assertEquals(9.5f, singleDy, 1e-5f)

        // Non-finite samples are safely ignored without poisoning valid motion
        val (safeDx, safeDy) = HardwareInputMapper.sumCapturedPointerRelativeDelta(
            historySize = 2,
            historicalX = { if (it == 0) Float.NaN else 5.0f },
            historicalY = { if (it == 1) Float.POSITIVE_INFINITY else -3.0f },
            currentX = 2.0f,
            currentY = Float.NEGATIVE_INFINITY
        )
        assertEquals(7.0f, safeDx, 1e-5f)
        assertEquals(-3.0f, safeDy, 1e-5f)
    }
}
