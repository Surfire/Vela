package app.vela.android

import app.vela.android.session.SessionBackGuard
import app.vela.android.session.SessionBackGuard.Action
import app.vela.android.session.SessionBackGuard.State
import org.junit.Assert.assertEquals
import org.junit.Test

class SessionBackGuardTest {

    @Test
    fun dismissesMoreAndWindowsDrawersBeforeDisconnecting() {
        assertEquals(
            Action.DISMISS_MORE_DRAWER,
            SessionBackGuard.decide(
                State(showMoreSheet = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        assertEquals(
            Action.DISMISS_WINDOWS_DRAWER,
            SessionBackGuard.decide(
                State(showWindowsSheet = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        assertEquals(
            Action.DISMISS_SHORTCUT_EDITOR,
            SessionBackGuard.decide(
                State(showShortcutEditorSheet = true, showMoreSheet = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        assertEquals(
            Action.DISMISS_GESTURE_SETTINGS_SHEET,
            SessionBackGuard.decide(
                State(showGestureSettingsSheet = true, showMoreSheet = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        assertEquals(
            Action.DISMISS_SHORTCUT_EDITOR,
            SessionBackGuard.decide(
                State(showShortcutEditorSheet = true, showGestureSettingsSheet = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        assertEquals(
            Action.DISMISS_WINDOWS_PASSWORD_DIALOG,
            SessionBackGuard.decide(
                State(showWindowsPasswordDialog = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
    }

    @Test
    fun requiresDoubleBackWithinTwoSecondsWhileConnectedOrReconnecting() {
        val connected = State(isConnected = true)
        assertEquals(
            Action.WARN_PRESS_BACK_AGAIN,
            SessionBackGuard.decide(connected, nowMs = 5_000L, lastBackPressMs = 0L)
        )
        assertEquals(
            Action.DISCONNECT_AND_EXIT,
            SessionBackGuard.decide(connected, nowMs = 6_400L, lastBackPressMs = 5_000L)
        )
        // Expired window (>2s) must warn again instead of disconnecting on accidental swipe.
        assertEquals(
            Action.WARN_PRESS_BACK_AGAIN,
            SessionBackGuard.decide(connected, nowMs = 7_500L, lastBackPressMs = 5_000L)
        )
        assertEquals(
            Action.WARN_PRESS_BACK_AGAIN,
            SessionBackGuard.decide(State(isReconnecting = true), nowMs = 5_000L, lastBackPressMs = 0L)
        )
    }

    @Test
    fun exitsImmediatelyWhenDisconnectedAndNoOverlaysOpen() {
        assertEquals(
            Action.DISCONNECT_AND_EXIT,
            SessionBackGuard.decide(State(isConnected = false, isReconnecting = false), nowMs = 5_000L, lastBackPressMs = 0L)
        )
    }

    @Test
    fun dismissesGamepadSettingsSheetAndExitsVirtualGamepadEditModeBeforeDisconnecting() {
        // Gamepad settings sheet dismisses before More drawer & before edit mode
        assertEquals(
            Action.DISMISS_GAMEPAD_SETTINGS_SHEET,
            SessionBackGuard.decide(
                State(showGamepadSettingsSheet = true, showMoreSheet = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        assertEquals(
            Action.DISMISS_GAMEPAD_SETTINGS_SHEET,
            SessionBackGuard.decide(
                State(showGamepadSettingsSheet = true, virtualGamepadEditMode = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        // Existing priority preserved: Gesture settings sheet & Shortcut editor still take precedence if both set
        assertEquals(
            Action.DISMISS_GESTURE_SETTINGS_SHEET,
            SessionBackGuard.decide(
                State(showGestureSettingsSheet = true, showGamepadSettingsSheet = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        // Virtual gamepad edit mode exits cleanly instead of triggering double-back disconnect
        assertEquals(
            Action.EXIT_VIRTUAL_GAMEPAD_EDIT_MODE,
            SessionBackGuard.decide(
                State(virtualGamepadEditMode = true, isConnected = true),
                nowMs = 10_000L,
                lastBackPressMs = 9_500L
            )
        )
        assertEquals(
            Action.EXIT_VIRTUAL_GAMEPAD_EDIT_MODE,
            SessionBackGuard.decide(
                State(virtualGamepadEditMode = true, isConnected = false),
                nowMs = 10_000L,
                lastBackPressMs = 0L
            )
        )
    }
}
