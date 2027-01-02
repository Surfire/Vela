package app.vela.android.input

/**
 * High-level trackpad gesture preset controlling how multi-finger desktop actions are invoked.
 */
enum class GesturePreset(val prefKey: String) {
    /**
     * Clean 1/2-finger touchpad on canvas + collapsed dock/capsule handle swipe
     * (3-finger canvas gestures disabled; default safe preset on phones `smallestWidthDp < 600`).
     */
    ONE_HANDED_CAPSULE("one_handed_capsule"),

    /**
     * 220ms stationary 1-finger hold haptic-armed modifier + 2nd-finger desktop gestures
     * (max 2 simultaneous fingers, 100% immune to Chinese ROM 3-finger screenshot/split-screen;
     * default safe preset on tablets `smallestWidthDp >= 600`).
     */
    CHORDED_MODIFIER("chorded_modifier"),

    /**
     * Full 1/2/3-finger MacBook-style trackpad gestures (opt-in after confirming system 3-finger
     * screenshot/split-screen gestures are disabled).
     */
    MAC_NATIVE("mac_native");

    companion object {
        const val TABLET_SMALLEST_WIDTH_DP: Int = 600

        /**
         * Returns the conflict-free default preset for the device's form factor:
         * - Phones (`smallestWidthDp < 600`): [ONE_HANDED_CAPSULE]
         * - Tablets / unfolded foldables (`smallestWidthDp >= 600`): [CHORDED_MODIFIER]
         */
        fun defaultForSmallestWidthDp(smallestWidthDp: Int): GesturePreset =
            if (smallestWidthDp >= TABLET_SMALLEST_WIDTH_DP) {
                CHORDED_MODIFIER
            } else {
                ONE_HANDED_CAPSULE
            }

        fun fromPrefKey(
            prefKey: String?,
            fallback: GesturePreset = ONE_HANDED_CAPSULE
        ): GesturePreset =
            entries.firstOrNull { it.prefKey == prefKey } ?: fallback
    }
}

/**
 * Mutually exclusive role assigned to 3-finger gestures when [GesturePreset.MAC_NATIVE] is active.
 */
enum class ThreeFingerRole(val prefKey: String) {
    /** 3-finger L/R Switch Space, Up Mission Control, Down Expose/Show Desktop, Tap Middle Click. */
    WORKSPACE_GESTURES("workspace"),

    /** MacBook Accessibility-style 3-finger Left-button drag with optional 250ms Drag Lock. */
    THREE_FINGER_DRAG("drag");

    companion object {
        fun fromPrefKey(prefKey: String?): ThreeFingerRole =
            entries.firstOrNull { it.prefKey == prefKey } ?: WORKSPACE_GESTURES
    }
}

/**
 * Role assigned to the 2nd finger while Finger 1 is haptic-armed in [GesturePreset.CHORDED_MODIFIER].
 */
enum class ChordedSecondaryRole(val prefKey: String) {
    /** Finger 2 swipes L/R/U/D for workspace actions and taps for Middle Click. */
    WORKSPACE_GESTURES("workspace"),

    /** Finger 2 moves the cursor while holding Left button for occlusion-free precision drag. */
    PRECISION_DRAG("drag");

    companion object {
        fun fromPrefKey(prefKey: String?): ChordedSecondaryRole =
            entries.firstOrNull { it.prefKey == prefKey } ?: WORKSPACE_GESTURES
    }
}

/**
 * Hot-swappable trackpad ergonomics & gesture configuration consumed by [TouchpadGestureEngine].
 */
data class TouchpadTuningConfig(
    val preset: GesturePreset = GesturePreset.ONE_HANDED_CAPSULE,
    val pointerSpeed: Float = DEFAULT_SPEED,
    val scrollSpeed: Float = DEFAULT_SPEED,
    val naturalScroll: Boolean = true,
    val scrollInertiaEnabled: Boolean = true,
    val dragLockEnabled: Boolean = true,
    val twoFingerBackForwardEnabled: Boolean = true,
    val threeFingerRole: ThreeFingerRole = ThreeFingerRole.WORKSPACE_GESTURES,
    val chordedSecondaryRole: ChordedSecondaryRole = ChordedSecondaryRole.WORKSPACE_GESTURES
) {
    fun sanitized(): TouchpadTuningConfig = copy(
        pointerSpeed = sanitizeSpeed(pointerSpeed),
        scrollSpeed = sanitizeSpeed(scrollSpeed)
    )

    companion object {
        const val MIN_SPEED: Float = 0.5f
        const val MAX_SPEED: Float = 2.0f
        const val DEFAULT_SPEED: Float = 1.0f

        val DEFAULT: TouchpadTuningConfig = TouchpadTuningConfig()

        fun defaultForSmallestWidthDp(smallestWidthDp: Int): TouchpadTuningConfig =
            TouchpadTuningConfig(preset = GesturePreset.defaultForSmallestWidthDp(smallestWidthDp))

        fun sanitizeSpeed(value: Float): Float =
            if (value.isFinite()) value.coerceIn(MIN_SPEED, MAX_SPEED) else DEFAULT_SPEED
    }
}

/**
 * Semantic haptic cues emitted by [TouchpadGestureEngine] so the UI can map distinct physical
 * feedback amplitudes/waveforms per gesture transition.
 */
enum class TouchpadHapticKind {
    LIGHT_TAP,
    RIGHT_CLICK,
    DRAG_LOCK_ENGAGE,
    MODIFIER_ARMED,
    GESTURE_TRIGGER,
    BACK_FORWARD_DETENT
}

/**
 * High-level remote desktop actions recognized by [TouchpadGestureEngine].
 */
enum class RemoteDesktopGestureAction {
    SWITCH_SPACE_PREV,
    SWITCH_SPACE_NEXT,
    MISSION_CONTROL,
    SHOW_DESKTOP_OR_EXPOSE,
    MIDDLE_CLICK,
    NAVIGATE_BACK,
    NAVIGATE_FORWARD
}

/**
 * One discrete Vela wire keyboard step (`macKeycode` + [MacModifiers] bitmask + `down` state).
 */
data class KeyStep(
    val macKeycode: Int,
    val modifiers: Int,
    val down: Boolean
)

/**
 * Host-OS-resolved wire command produced by [RemoteGestureActionMapper].
 */
sealed class MappedRemoteAction {
    data class SwitchSpace(val direction: Int) : MappedRemoteAction()
    data object MiddleClick : MappedRemoteAction()
    data class KeySequence(val steps: List<KeyStep>) : MappedRemoteAction()
}

/**
 * Pure Kotlin mapper translating [RemoteDesktopGestureAction] + `hostOs` (`"macos"` vs `"windows"`)
 * into exact Vela wire actions using [MacModifiers] (`SHIFT=0x01`, `CONTROL=0x02`, `OPTION=0x04`,
 * `COMMAND=0x08`) and US ANSI macOS virtual keycodes matching both macOS `InputAndAXEngine.swift`
 * and Windows `windows/src/keymap.rs`.
 */
object RemoteGestureActionMapper {
    private const val KEYCODE_D: Int = 2
    private const val KEYCODE_RIGHT_BRACKET: Int = 30
    private const val KEYCODE_LEFT_BRACKET: Int = 33
    private const val KEYCODE_TAB: Int = 48
    private const val KEYCODE_LWIN: Int = 55
    private const val KEYCODE_LEFT_ARROW: Int = 123
    private const val KEYCODE_RIGHT_ARROW: Int = 124
    private const val KEYCODE_DOWN_ARROW: Int = 125
    private const val KEYCODE_UP_ARROW: Int = 126

    private val SWITCH_SPACE_PREV_ACTION = MappedRemoteAction.SwitchSpace(-1)
    private val SWITCH_SPACE_NEXT_ACTION = MappedRemoteAction.SwitchSpace(+1)

    // macOS Mission Control: Ctrl+Up
    private val MAC_MISSION_CONTROL = MappedRemoteAction.KeySequence(
        listOf(
            KeyStep(KEYCODE_UP_ARROW, MacModifiers.CONTROL, down = true),
            KeyStep(KEYCODE_UP_ARROW, MacModifiers.CONTROL, down = false)
        )
    )

    // Windows Task View: standalone LWin down -> Tab down/up -> LWin up
    private val WIN_TASK_VIEW = MappedRemoteAction.KeySequence(
        listOf(
            KeyStep(KEYCODE_LWIN, 0, down = true),
            KeyStep(KEYCODE_TAB, 0, down = true),
            KeyStep(KEYCODE_TAB, 0, down = false),
            KeyStep(KEYCODE_LWIN, 0, down = false)
        )
    )

    // macOS App Expose: Ctrl+Down
    private val MAC_EXPOSE = MappedRemoteAction.KeySequence(
        listOf(
            KeyStep(KEYCODE_DOWN_ARROW, MacModifiers.CONTROL, down = true),
            KeyStep(KEYCODE_DOWN_ARROW, MacModifiers.CONTROL, down = false)
        )
    )

    // Windows Show Desktop: standalone LWin down -> D down/up -> LWin up
    private val WIN_SHOW_DESKTOP = MappedRemoteAction.KeySequence(
        listOf(
            KeyStep(KEYCODE_LWIN, 0, down = true),
            KeyStep(KEYCODE_D, 0, down = true),
            KeyStep(KEYCODE_D, 0, down = false),
            KeyStep(KEYCODE_LWIN, 0, down = false)
        )
    )

    // macOS Back: Cmd+[
    private val MAC_NAVIGATE_BACK = MappedRemoteAction.KeySequence(
        listOf(
            KeyStep(KEYCODE_LEFT_BRACKET, MacModifiers.COMMAND, down = true),
            KeyStep(KEYCODE_LEFT_BRACKET, MacModifiers.COMMAND, down = false)
        )
    )

    // Windows Back: Alt+Left (MacModifiers.OPTION -> VK_LMENU)
    private val WIN_NAVIGATE_BACK = MappedRemoteAction.KeySequence(
        listOf(
            KeyStep(KEYCODE_LEFT_ARROW, MacModifiers.OPTION, down = true),
            KeyStep(KEYCODE_LEFT_ARROW, MacModifiers.OPTION, down = false)
        )
    )

    // macOS Forward: Cmd+]
    private val MAC_NAVIGATE_FORWARD = MappedRemoteAction.KeySequence(
        listOf(
            KeyStep(KEYCODE_RIGHT_BRACKET, MacModifiers.COMMAND, down = true),
            KeyStep(KEYCODE_RIGHT_BRACKET, MacModifiers.COMMAND, down = false)
        )
    )

    // Windows Forward: Alt+Right (MacModifiers.OPTION -> VK_LMENU)
    private val WIN_NAVIGATE_FORWARD = MappedRemoteAction.KeySequence(
        listOf(
            KeyStep(KEYCODE_RIGHT_ARROW, MacModifiers.OPTION, down = true),
            KeyStep(KEYCODE_RIGHT_ARROW, MacModifiers.OPTION, down = false)
        )
    )

    fun map(
        action: RemoteDesktopGestureAction,
        hostOs: String = "macos"
    ): MappedRemoteAction {
        val isWindows = hostOs.trim().equals("windows", ignoreCase = true)
        return when (action) {
            RemoteDesktopGestureAction.SWITCH_SPACE_PREV -> SWITCH_SPACE_PREV_ACTION
            RemoteDesktopGestureAction.SWITCH_SPACE_NEXT -> SWITCH_SPACE_NEXT_ACTION
            RemoteDesktopGestureAction.MIDDLE_CLICK -> MappedRemoteAction.MiddleClick
            RemoteDesktopGestureAction.MISSION_CONTROL ->
                if (isWindows) WIN_TASK_VIEW else MAC_MISSION_CONTROL
            RemoteDesktopGestureAction.SHOW_DESKTOP_OR_EXPOSE ->
                if (isWindows) WIN_SHOW_DESKTOP else MAC_EXPOSE
            RemoteDesktopGestureAction.NAVIGATE_BACK ->
                if (isWindows) WIN_NAVIGATE_BACK else MAC_NAVIGATE_BACK
            RemoteDesktopGestureAction.NAVIGATE_FORWARD ->
                if (isWindows) WIN_NAVIGATE_FORWARD else MAC_NAVIGATE_FORWARD
        }
    }
}
