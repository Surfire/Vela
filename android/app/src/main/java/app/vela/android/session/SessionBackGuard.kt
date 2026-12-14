package app.vela.android.session

/**
 * Deterministic Back-button / edge-swipe navigation policy for [app.vela.android.SessionActivity]:
 * 1. Always dismisses any open in-session drawer, dialog, or transient overlay first.
 * 2. When connected or reconnecting with no overlays open, requires two Back presses within
 *    [DOUBLE_BACK_WINDOW_MS] (2.0s) before disconnecting so accidental edge swipes never drop a session.
 */
object SessionBackGuard {
    const val DOUBLE_BACK_WINDOW_MS = 2_000L

    enum class Action {
        DISMISS_WINDOWS_PASSWORD_DIALOG,
        DISMISS_SHORTCUT_EDITOR,
        DISMISS_GESTURE_SETTINGS_SHEET,
        DISMISS_GAMEPAD_SETTINGS_SHEET,
        DISMISS_MORE_DRAWER,
        DISMISS_WINDOWS_DRAWER,
        DISMISS_VOICE_CAPSULE,
        DISMISS_FOCUS_NOTICE,
        EXIT_VIRTUAL_GAMEPAD_EDIT_MODE,
        WARN_PRESS_BACK_AGAIN,
        DISCONNECT_AND_EXIT
    }

    data class State(
        val showWindowsPasswordDialog: Boolean = false,
        val showShortcutEditorSheet: Boolean = false,
        val showGestureSettingsSheet: Boolean = false,
        val showGamepadSettingsSheet: Boolean = false,
        val showMoreSheet: Boolean = false,
        val showWindowsSheet: Boolean = false,
        val hasVoiceCapsule: Boolean = false,
        val hasFocusNotice: Boolean = false,
        val virtualGamepadEditMode: Boolean = false,
        val isConnected: Boolean = false,
        val isReconnecting: Boolean = false
    )

    fun decide(state: State, nowMs: Long, lastBackPressMs: Long): Action = when {
        state.showWindowsPasswordDialog -> Action.DISMISS_WINDOWS_PASSWORD_DIALOG
        state.showShortcutEditorSheet -> Action.DISMISS_SHORTCUT_EDITOR
        state.showGestureSettingsSheet -> Action.DISMISS_GESTURE_SETTINGS_SHEET
        state.showGamepadSettingsSheet -> Action.DISMISS_GAMEPAD_SETTINGS_SHEET
        state.showMoreSheet -> Action.DISMISS_MORE_DRAWER
        state.showWindowsSheet -> Action.DISMISS_WINDOWS_DRAWER
        state.hasVoiceCapsule -> Action.DISMISS_VOICE_CAPSULE
        state.hasFocusNotice -> Action.DISMISS_FOCUS_NOTICE
        state.virtualGamepadEditMode -> Action.EXIT_VIRTUAL_GAMEPAD_EDIT_MODE
        state.isConnected || state.isReconnecting -> {
            val delta = nowMs - lastBackPressMs
            if (lastBackPressMs > 0L && delta in 0L..DOUBLE_BACK_WINDOW_MS) {
                Action.DISCONNECT_AND_EXIT
            } else {
                Action.WARN_PRESS_BACK_AGAIN
            }
        }
        else -> Action.DISCONNECT_AND_EXIT
    }
}
