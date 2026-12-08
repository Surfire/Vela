package app.vela.android.session

import app.vela.android.input.MacModifiers

/**
 * Resolution of remote host lock-screen UX across macOS and Windows hosts.
 *
 * - [UNLOCKED]: Normal virtual display session.
 * - [MAC_RFB]: macOS lock screen -> Apple Screen Sharing RFB `:5900` overlay.
 * - [WINDOWS_LIVE_SERVICE]: Windows lock screen with Vela SYSTEM service active ->
 *   keep the live QUIC Winlogon video/still stream visible and show the compact
 *   floating Windows Lock Unlock Bar (Ctrl+Alt+Del SAS + Biometric/PIN unlock).
 * - [WINDOWS_USER_MODE_NOTICE]: Windows lock screen in portable/user mode (no SYSTEM service) ->
 *   show a centered informational card with a keyframe refresh action (never Apple RFB).
 */
enum class LockScreenMode {
    UNLOCKED,
    MAC_RFB,
    WINDOWS_LIVE_SERVICE,
    WINDOWS_USER_MODE_NOTICE
}

data class LockScreenDecision(
    val mode: LockScreenMode,
    val isLocked: Boolean,
    val useMacRfb: Boolean,
    val keepLiveStream: Boolean,
    val canSendSas: Boolean,
    val showWindowsUnlockBar: Boolean,
    val showWindowsUserModeCard: Boolean
)

/**
 * Pure Kotlin, JVM-testable policy for cross-OS lock-screen handling and Windows SAS key synthesis.
 */
object WindowsLockUnlockPolicy {
    /** US ANSI Forward Delete keycode (`KeyEvent.KEYCODE_FORWARD_DEL` -> `117`, Windows `VK_DELETE`). */
    const val SAS_MAC_KEYCODE: Int = 117

    /** Unified Vela modifier bitmask for Ctrl + Alt (`CONTROL = 0x02 | OPTION = 0x04 = 0x06`). */
    const val SAS_MODIFIERS: Int = MacModifiers.CONTROL or MacModifiers.OPTION

    /** US ANSI Return keycode (`KeyEvent.KEYCODE_ENTER` -> `36`). */
    const val RETURN_MAC_KEYCODE: Int = 36

    /** Delay between committing Windows lock-screen PIN/password text and tapping Return. */
    const val PASSWORD_ENTER_DELAY_MS: Long = 80L

    fun isWindowsHost(hostOs: String?): Boolean =
        hostOs?.trim().equals("windows", ignoreCase = true)

    fun hostDisplayLabel(hostOs: String?): String =
        if (isWindowsHost(hostOs)) "Windows" else "Mac"

    fun unlockedToastText(hostOs: String?): String =
        "${hostDisplayLabel(hostOs)} 已解锁"

    fun shouldAllowManualRfbUnlock(hostOs: String?, hasRfbCandidates: Boolean): Boolean =
        !isWindowsHost(hostOs) && hasRfbCandidates

    fun resolve(
        hostOs: String?,
        locked: Boolean,
        screenSharingAvailable: Boolean
    ): LockScreenDecision {
        if (!locked) {
            return LockScreenDecision(
                mode = LockScreenMode.UNLOCKED,
                isLocked = false,
                useMacRfb = false,
                keepLiveStream = true,
                canSendSas = false,
                showWindowsUnlockBar = false,
                showWindowsUserModeCard = false
            )
        }
        if (isWindowsHost(hostOs)) {
            return if (screenSharingAvailable) {
                LockScreenDecision(
                    mode = LockScreenMode.WINDOWS_LIVE_SERVICE,
                    isLocked = true,
                    useMacRfb = false,
                    keepLiveStream = true,
                    canSendSas = true,
                    showWindowsUnlockBar = true,
                    showWindowsUserModeCard = false
                )
            } else {
                LockScreenDecision(
                    mode = LockScreenMode.WINDOWS_USER_MODE_NOTICE,
                    isLocked = true,
                    useMacRfb = false,
                    keepLiveStream = false,
                    canSendSas = false,
                    showWindowsUnlockBar = false,
                    showWindowsUserModeCard = true
                )
            }
        }
        return LockScreenDecision(
            mode = LockScreenMode.MAC_RFB,
            isLocked = true,
            useMacRfb = true,
            keepLiveStream = false,
            canSendSas = false,
            showWindowsUnlockBar = false,
            showWindowsUserModeCard = false
        )
    }
}
