package app.vela.android.session

import app.vela.android.input.MacModifiers

/**
 * Single authoritative input-ownership state for an active remote session.
 *
 * Invariant: hardware keyboard, mouse, pointer capture, and gamepad routing MUST consult
 * [SessionInputOwner] instead of ad-hoc UI visibility checks so local overlays (Tap Quick
 * Switcher, Voice Preview Capsule, Lock/Unlock, Modal Sheets, or external overlays) can NEVER
 * leak keystrokes or mouse clicks into the remote desktop, and leaving [REMOTE_CANVAS] atomically
 * flushes held remote modifiers/buttons and releases Android pointer capture.
 */
enum class SessionInputOwner {
    /** L5: Remote lock/unlock cards, live RFB unlock screen, Windows password dialog, access-denied. */
    LOCK_UNLOCK,

    /** L4/L5: External overlay hook (e.g. an expanded overlay panel capturing local input). */
    EXTERNAL_OVERLAY,

    /** L3/L4: Local text drafting inside the session (Voice Preview Capsule). */
    LOCAL_EDIT,

    /** L3/L4: In-session modal sheets, Tap Quick Switcher, File Offer, or AX Inspect card. */
    MODAL_PANEL,

    /** L0 blocked: disconnected, awaiting first frame, or active host/display switch transition. */
    BLOCKED,

    /** L1/L2: On-screen virtual gamepad overlay active (desktop touch gestures paused). */
    VIRTUAL_GAMEPAD,

    /** L0: Normal remote desktop canvas owns keyboard, mouse, stylus, touch, and gamepad input. */
    REMOTE_CANVAS;

    /** Whether hardware keyboard events should route to the remote desktop session. */
    val allowsRemoteHardwareKeyboard: Boolean
        get() = this == REMOTE_CANVAS

    /** Whether hardware mouse / stylus / pointer capture events should route to the remote canvas. */
    val allowsRemoteHardwareMouse: Boolean
        get() = this == REMOTE_CANVAS

    /** Whether physical Bluetooth/USB gamepad events should route to the remote host. */
    val allowsRemoteHardwareGamepad: Boolean
        get() = this == REMOTE_CANVAS || this == VIRTUAL_GAMEPAD

    /** Whether hardware keyboard events should route to the live Apple RFB lock-screen view. */
    fun allowsRfbLiveHardwareKeyboard(rfbConnected: Boolean): Boolean =
        this == LOCK_UNLOCK && rfbConnected
}

/**
 * Pure snapshot of all session overlay & transport flags that determine [SessionInputOwner].
 */
data class SessionInputOwnerInputs(
    val isRemoteCanvasAllowed: Boolean = false,
    val showRfbUnlockUi: Boolean = false,
    val showWindowsPasswordDialog: Boolean = false,
    val showAccessDeniedCard: Boolean = false,
    val showMacQuicUnlockCard: Boolean = false,
    val externalOverlayCapturesInput: Boolean = false,
    val hasVoiceCapsule: Boolean = false,
    val showTapQuickSwitcher: Boolean = false,
    val showTvSessionControl: Boolean = false,
    val showWindowsSheet: Boolean = false,
    val showMoreSheet: Boolean = false,
    val showShortcutEditorSheet: Boolean = false,
    val showGestureSettingsSheet: Boolean = false,
    val showGamepadSettingsSheet: Boolean = false,
    val hasPendingIncomingFileOffer: Boolean = false,
    val hasAxInspectSnapshot: Boolean = false,
    val virtualGamepadVisible: Boolean = false,
    val virtualGamepadEditMode: Boolean = false
)

/**
 * Pure JVM-testable resolver & transition detector for [SessionInputOwner].
 */
object SessionInputOwnership {
    fun resolve(inputs: SessionInputOwnerInputs): SessionInputOwner = when {
        inputs.showRfbUnlockUi ||
            inputs.showWindowsPasswordDialog ||
            inputs.showAccessDeniedCard ||
            inputs.showMacQuicUnlockCard -> SessionInputOwner.LOCK_UNLOCK

        inputs.externalOverlayCapturesInput -> SessionInputOwner.EXTERNAL_OVERLAY

        inputs.hasVoiceCapsule -> SessionInputOwner.LOCAL_EDIT

        inputs.showTapQuickSwitcher ||
            inputs.showTvSessionControl ||
            inputs.showShortcutEditorSheet ||
            inputs.showGestureSettingsSheet ||
            inputs.showGamepadSettingsSheet ||
            inputs.showMoreSheet ||
            inputs.showWindowsSheet ||
            inputs.hasPendingIncomingFileOffer ||
            inputs.hasAxInspectSnapshot -> SessionInputOwner.MODAL_PANEL

        !inputs.isRemoteCanvasAllowed -> SessionInputOwner.BLOCKED

        inputs.virtualGamepadVisible && !inputs.virtualGamepadEditMode -> SessionInputOwner.VIRTUAL_GAMEPAD

        else -> SessionInputOwner.REMOTE_CANVAS
    }

    /**
     * Returns `true` when transitioning from [previous] to [next] revokes remote canvas input
     * ownership and therefore MUST atomically release held remote keys/modifiers, mouse buttons,
     * active touch gestures, and Android pointer capture.
     */
    fun shouldFlushRemoteInputOnTransition(
        previous: SessionInputOwner,
        next: SessionInputOwner
    ): Boolean {
        if (previous == next) return false
        return (previous == SessionInputOwner.REMOTE_CANVAS || previous == SessionInputOwner.VIRTUAL_GAMEPAD) &&
            next != SessionInputOwner.REMOTE_CANVAS
    }
}

/**
 * Stateful tracker that detects ownership changes and invokes [onRevokeRemoteOwnership] exactly
 * once per departure from remote input ownership so modifiers and pointer capture never stick.
 */
class SessionInputOwnerTracker(
    initialOwner: SessionInputOwner = SessionInputOwner.BLOCKED
) {
    var currentOwner: SessionInputOwner = initialOwner
        private set

    fun update(
        inputs: SessionInputOwnerInputs,
        onRevokeRemoteOwnership: (previous: SessionInputOwner, next: SessionInputOwner) -> Unit = { _, _ -> }
    ): SessionInputOwner {
        val next = SessionInputOwnership.resolve(inputs)
        val previous = currentOwner
        if (previous != next) {
            currentOwner = next
            if (SessionInputOwnership.shouldFlushRemoteInputOnTransition(previous, next)) {
                onRevokeRemoteOwnership(previous, next)
            }
        }
        return next
    }
}

/**
 * Resolved wire key tap emitted when an IME text commit consumes latched sticky modifiers
 * (e.g. `Ctrl` or `Cmd`/`Alt` from the IME shortcut accessory bar).
 */
data class StickyImeKeyChord(
    val macKeycode: Int,
    val modifiers: Int
)

/**
 * Translates a single ASCII character committed by the Android soft keyboard while sticky
 * modifiers (`MacModifiers.*`) are armed into an exact US ANSI macOS virtual keycode + modifier
 * chord so shortcuts like `Ctrl+C`, `Cmd+Z`, `Ctrl+Shift+C`, or `Alt+F` work reliably from the
 * phone IME without leaving sticky modifiers latched.
 */
object ImeStickyModifierChordResolver {
    private val unshiftedAsciiToMacKeycode: Map<Char, Int> = mapOf(
        'a' to 0, 's' to 1, 'd' to 2, 'f' to 3, 'h' to 4, 'g' to 5, 'z' to 6, 'x' to 7,
        'c' to 8, 'v' to 9, 'b' to 11, 'q' to 12, 'w' to 13, 'e' to 14, 'r' to 15, 'y' to 16,
        't' to 17, '1' to 18, '2' to 19, '3' to 20, '4' to 21, '6' to 22, '5' to 23, '=' to 24,
        '9' to 25, '7' to 26, '-' to 27, '8' to 28, '0' to 29, ']' to 30, 'o' to 31, 'u' to 32,
        '[' to 33, 'i' to 34, 'p' to 35, 'l' to 37, 'j' to 38, '\'' to 39, 'k' to 40, ';' to 41,
        '\\' to 42, ',' to 43, '/' to 44, 'n' to 45, 'm' to 46, '.' to 47, '\t' to 48, ' ' to 49,
        '`' to 50
    )

    private val shiftedAsciiToMacKeycode: Map<Char, Int> = mapOf(
        '!' to 18, '@' to 19, '#' to 20, '$' to 21, '^' to 22, '%' to 23, '+' to 24,
        '(' to 25, '&' to 26, '_' to 27, '*' to 28, ')' to 29, '}' to 30, '{' to 33,
        '"' to 39, ':' to 41, '|' to 42, '<' to 43, '?' to 44, '>' to 47, '~' to 50
    )

    fun resolveTextCommit(text: String, stickyModifiers: Int): StickyImeKeyChord? {
        if (stickyModifiers == 0 || text.length != 1) return null
        val ch = text[0]
        if (ch in 'A'..'Z') {
            val code = unshiftedAsciiToMacKeycode[ch.lowercaseChar()] ?: return null
            return StickyImeKeyChord(
                macKeycode = code,
                modifiers = stickyModifiers or MacModifiers.SHIFT
            )
        }
        unshiftedAsciiToMacKeycode[ch]?.let { code ->
            return StickyImeKeyChord(macKeycode = code, modifiers = stickyModifiers)
        }
        shiftedAsciiToMacKeycode[ch]?.let { code ->
            return StickyImeKeyChord(
                macKeycode = code,
                modifiers = stickyModifiers or MacModifiers.SHIFT
            )
        }
        return null
    }
}
