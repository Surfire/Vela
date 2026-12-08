package app.vela.android

import android.view.KeyEvent
import app.vela.android.input.HardwareInputMapper
import app.vela.android.input.MacModifiers
import app.vela.android.session.LockScreenMode
import app.vela.android.session.WindowsLockUnlockPolicy
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class WindowsLockUnlockPolicyTest {

    @Test
    fun macOsLockedUsesAppleRfbMode() {
        val decision = WindowsLockUnlockPolicy.resolve(
            hostOs = "macos",
            locked = true,
            screenSharingAvailable = true
        )

        assertEquals(LockScreenMode.MAC_RFB, decision.mode)
        assertTrue(decision.isLocked)
        assertTrue(decision.useMacRfb)
        assertFalse(decision.keepLiveStream)
        assertFalse(decision.canSendSas)
        assertFalse(decision.showWindowsUnlockBar)
        assertFalse(decision.showWindowsUserModeCard)
    }

    @Test
    fun macOsLockedWithoutScreenSharingStillUsesAppleRfbOverlay() {
        val decision = WindowsLockUnlockPolicy.resolve(
            hostOs = "",
            locked = true,
            screenSharingAvailable = false
        )

        assertEquals(LockScreenMode.MAC_RFB, decision.mode)
        assertTrue(decision.useMacRfb)
        assertFalse(decision.keepLiveStream)
        assertFalse(decision.canSendSas)
    }

    @Test
    fun windowsLockedWithServiceAvailableUsesLiveWinlogonSasMode() {
        val decision = WindowsLockUnlockPolicy.resolve(
            hostOs = "windows",
            locked = true,
            screenSharingAvailable = true
        )

        assertEquals(LockScreenMode.WINDOWS_LIVE_SERVICE, decision.mode)
        assertTrue(decision.isLocked)
        assertFalse(decision.useMacRfb)
        assertTrue(decision.keepLiveStream)
        assertTrue(decision.canSendSas)
        assertTrue(decision.showWindowsUnlockBar)
        assertFalse(decision.showWindowsUserModeCard)
    }

    @Test
    fun windowsLockedWithServiceAvailableIsCaseAndWhitespaceInsensitive() {
        val decision = WindowsLockUnlockPolicy.resolve(
            hostOs = "  Windows  ",
            locked = true,
            screenSharingAvailable = true
        )

        assertEquals(LockScreenMode.WINDOWS_LIVE_SERVICE, decision.mode)
        assertFalse(decision.useMacRfb)
        assertTrue(decision.keepLiveStream)
        assertTrue(decision.canSendSas)
    }

    @Test
    fun windowsLockedInUserModeShowsNoticeAndNeverUsesRfb() {
        val decision = WindowsLockUnlockPolicy.resolve(
            hostOs = "windows",
            locked = true,
            screenSharingAvailable = false
        )

        assertEquals(LockScreenMode.WINDOWS_USER_MODE_NOTICE, decision.mode)
        assertTrue(decision.isLocked)
        assertFalse(decision.useMacRfb)
        assertFalse(decision.keepLiveStream)
        assertFalse(decision.canSendSas)
        assertFalse(decision.showWindowsUnlockBar)
        assertTrue(decision.showWindowsUserModeCard)
    }

    @Test
    fun unlockedStateDisablesAllLockOverlaysForBothOs() {
        for (os in listOf("macos", "windows")) {
            val decision = WindowsLockUnlockPolicy.resolve(
                hostOs = os,
                locked = false,
                screenSharingAvailable = false
            )
            assertEquals(LockScreenMode.UNLOCKED, decision.mode)
            assertFalse(decision.isLocked)
            assertFalse(decision.useMacRfb)
            assertTrue(decision.keepLiveStream)
            assertFalse(decision.canSendSas)
            assertFalse(decision.showWindowsUnlockBar)
            assertFalse(decision.showWindowsUserModeCard)
        }
    }

    @Test
    fun ctrlAltDelModifierBitmaskAndKeycodeMatchHardwareInputMapper() {
        val mapped = HardwareInputMapper.mapHardwareKey(
            keyCode = KeyEvent.KEYCODE_FORWARD_DEL,
            metaState = KeyEvent.META_CTRL_ON or KeyEvent.META_ALT_ON,
            hostOs = "windows"
        )
        assertNotNull(mapped)
        assertEquals(117, mapped!!.macKeycode)
        assertEquals(MacModifiers.CONTROL or MacModifiers.OPTION, mapped.modifiers)
        assertEquals(0x06, mapped.modifiers)

        assertEquals(mapped.macKeycode, WindowsLockUnlockPolicy.SAS_MAC_KEYCODE)
        assertEquals(mapped.modifiers, WindowsLockUnlockPolicy.SAS_MODIFIERS)
        assertEquals(
            HardwareInputMapper.mapKeyCodeToMac(KeyEvent.KEYCODE_ENTER),
            WindowsLockUnlockPolicy.RETURN_MAC_KEYCODE
        )
        assertEquals(80L, WindowsLockUnlockPolicy.PASSWORD_ENTER_DELAY_MS)
    }

    @Test
    fun toastAndManualRfbGateRespectHostOs() {
        assertEquals("Windows 已解锁", WindowsLockUnlockPolicy.unlockedToastText("windows"))
        assertEquals("Windows 已解锁", WindowsLockUnlockPolicy.unlockedToastText("WINDOWS"))
        assertEquals("Mac 已解锁", WindowsLockUnlockPolicy.unlockedToastText("macos"))
        assertEquals("Mac 已解锁", WindowsLockUnlockPolicy.unlockedToastText(""))

        assertFalse(WindowsLockUnlockPolicy.shouldAllowManualRfbUnlock("windows", hasRfbCandidates = true))
        assertTrue(WindowsLockUnlockPolicy.shouldAllowManualRfbUnlock("macos", hasRfbCandidates = true))
        assertFalse(WindowsLockUnlockPolicy.shouldAllowManualRfbUnlock("macos", hasRfbCandidates = false))
    }
}
