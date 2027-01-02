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
        DISMISS_RFB_UNLOCK_UI,
        DISMISS_WINDOWS_PASSWORD_DIALOG,
        DISMISS_EXTERNAL_OVERLAY,
        DISMISS_TAP_QUICK_SWITCHER,
        DISMISS_SHORTCUT_EDITOR,
        DISMISS_GESTURE_SETTINGS_SHEET,
        DISMISS_GAMEPAD_SETTINGS_SHEET,
        POP_CONTROL_CENTER_SUB_PAGE,
        DISMISS_MORE_DRAWER,
        DISMISS_TV_SESSION_CONTROL,
        DISMISS_WINDOWS_DRAWER,
        DISMISS_VOICE_CAPSULE,
        DISMISS_INCOMING_FILE_OFFER,
        DISMISS_AX_INSPECT,
        DISMISS_FOCUS_NOTICE,
        EXIT_VIRTUAL_GAMEPAD_EDIT_MODE,
        OPEN_TV_SESSION_CONTROL,
        WARN_PRESS_BACK_AGAIN,
        DISCONNECT_AND_EXIT
    }

    data class State(
        val showRfbUnlockUi: Boolean = false,
        val showWindowsPasswordDialog: Boolean = false,
        val hasExternalExpandedOverlay: Boolean = false,
        val showTapQuickSwitcher: Boolean = false,
        val showShortcutEditorSheet: Boolean = false,
        val showGestureSettingsSheet: Boolean = false,
        val showGamepadSettingsSheet: Boolean = false,
        val showMoreSheet: Boolean = false,
        val hasControlCenterSubPage: Boolean = false,
        val showTvSessionControl: Boolean = false,
        val showWindowsSheet: Boolean = false,
        val hasVoiceCapsule: Boolean = false,
        val hasPendingIncomingFileOffer: Boolean = false,
        val hasAxInspectSnapshot: Boolean = false,
        val hasFocusNotice: Boolean = false,
        val virtualGamepadEditMode: Boolean = false,
        val isTvMode: Boolean = false,
        val isConnected: Boolean = false,
        val isReconnecting: Boolean = false
    )

    fun decide(state: State, nowMs: Long, lastBackPressMs: Long): Action = when {
        state.showRfbUnlockUi -> Action.DISMISS_RFB_UNLOCK_UI
        state.showWindowsPasswordDialog -> Action.DISMISS_WINDOWS_PASSWORD_DIALOG
        state.hasExternalExpandedOverlay -> Action.DISMISS_EXTERNAL_OVERLAY
        state.showTapQuickSwitcher -> Action.DISMISS_TAP_QUICK_SWITCHER
        state.showShortcutEditorSheet -> Action.DISMISS_SHORTCUT_EDITOR
        state.showGestureSettingsSheet -> Action.DISMISS_GESTURE_SETTINGS_SHEET
        state.showGamepadSettingsSheet -> Action.DISMISS_GAMEPAD_SETTINGS_SHEET
        state.showMoreSheet && state.hasControlCenterSubPage -> Action.POP_CONTROL_CENTER_SUB_PAGE
        state.showMoreSheet -> Action.DISMISS_MORE_DRAWER
        state.showTvSessionControl -> Action.DISMISS_TV_SESSION_CONTROL
        state.showWindowsSheet -> Action.DISMISS_WINDOWS_DRAWER
        state.hasVoiceCapsule -> Action.DISMISS_VOICE_CAPSULE
        state.hasPendingIncomingFileOffer -> Action.DISMISS_INCOMING_FILE_OFFER
        state.hasAxInspectSnapshot -> Action.DISMISS_AX_INSPECT
        state.hasFocusNotice -> Action.DISMISS_FOCUS_NOTICE
        state.virtualGamepadEditMode -> Action.EXIT_VIRTUAL_GAMEPAD_EDIT_MODE
        state.isConnected || state.isReconnecting -> {
            if (state.isTvMode) {
                Action.OPEN_TV_SESSION_CONTROL
            } else {
                val delta = nowMs - lastBackPressMs
                if (lastBackPressMs > 0L && delta in 0L..DOUBLE_BACK_WINDOW_MS) {
                    Action.DISCONNECT_AND_EXIT
                } else {
                    Action.WARN_PRESS_BACK_AGAIN
                }
            }
        }
        else -> Action.DISCONNECT_AND_EXIT
    }
}
