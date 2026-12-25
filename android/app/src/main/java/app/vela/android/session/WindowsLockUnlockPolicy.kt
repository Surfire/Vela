package app.vela.android.session

import app.vela.android.input.MacModifiers

/**
 * Resolution of remote host lock-screen & secure-desktop UX across macOS and Windows hosts.
 *
 * - [UNLOCKED]: Normal interactive desktop session.
 * - [MAC_RFB]: Legacy macOS host (`!supportsDesktopStateV2`) -> direct Apple Screen Sharing RFB `:5900`.
 * - [MAC_QUIC_UNLOCK]: Modern macOS host (`ProtocolExtensionCapabilities.version >= 2` + `supportsDesktopStateV2`) ->
 *   host-side loopback RFB over mTLS 1.3 QUIC (`StillFrame (0x02)` + `UnlockSessionRequest/Response`),
 *   working over Iroh P2P WAN (5G), USB, IPv6, and LAN without direct TCP `:5900`.
 * - [WINDOWS_LIVE_SERVICE]: Windows `locked` / `pre_logon` with Vela SYSTEM service active ->
 *   keep the live QUIC Winlogon video/still stream visible and show the compact floating Unlock Bar
 *   (Ctrl+Alt+Del SAS + Biometric/Password unlock via `UnlockSessionRequest` on v2 or `TextCommit` on legacy).
 * - [WINDOWS_USER_MODE_NOTICE]: Legacy Windows lock screen without SYSTEM service -> actionable notice card.
 * - [SECURE_PROMPT]: Windows UAC or macOS `SecurityAgent` / `IsSecureEventInputEnabled` -> non-blocking
 *   status pill (`"UAC / 安全输入模式 — 可直接点击或键入"`), NO password auto-unlock bar.
 * - [ACCESS_DENIED]: Actionable remediation card (macOS: enable Screen Sharing; Windows: install SYSTEM service).
 * - [TRANSITIONING]: Desktop/session transition -> retain last rendered frame underneath `"正在切换桌面…"` pill.
 */
enum class LockScreenMode {
    UNLOCKED,
    MAC_RFB,
    MAC_QUIC_UNLOCK,
    WINDOWS_LIVE_SERVICE,
    WINDOWS_USER_MODE_NOTICE,
    SECURE_PROMPT,
    ACCESS_DENIED,
    TRANSITIONING
}

data class LockScreenDecision(
    val mode: LockScreenMode,
    val isLocked: Boolean,
    val useMacRfb: Boolean,
    val keepLiveStream: Boolean,
    val canSendSas: Boolean,
    val showWindowsUnlockBar: Boolean,
    val showWindowsUserModeCard: Boolean,
    val useQuicUnlockSession: Boolean = false,
    val showUnlockBar: Boolean = showWindowsUnlockBar,
    val showSecurePromptPill: Boolean = false,
    val showAccessDeniedCard: Boolean = showWindowsUserModeCard,
    val showTransitioningPill: Boolean = false,
    val isPreLogon: Boolean = false,
    val statusBannerText: String = "",
    val accessDeniedMessage: String = ""
)

/**
 * Pure Kotlin, JVM-testable policy for cross-OS lock-screen handling, unified v2 `DesktopStateV2` +
 * `UnlockSessionRequest` routing, and Windows SAS key synthesis.
 */
object WindowsLockUnlockPolicy {
    /** US ANSI Forward Delete keycode (`KeyEvent.KEYCODE_FORWARD_DEL` -> `117`, Windows `VK_DELETE`). */
    const val SAS_MAC_KEYCODE: Int = 117

    /** Unified Vela modifier bitmask for Ctrl + Alt (`CONTROL = 0x02 | OPTION = 0x04 = 0x06`). */
    const val SAS_MODIFIERS: Int = MacModifiers.CONTROL or MacModifiers.OPTION

    /** US ANSI Return keycode (`KeyEvent.KEYCODE_ENTER` -> `36`). */
    const val RETURN_MAC_KEYCODE: Int = 36

    /** Delay between committing Windows lock-screen PIN/password text and tapping Return (legacy fallback). */
    const val PASSWORD_ENTER_DELAY_MS: Long = 80L

    const val SECURE_PROMPT_PILL_TEXT: String = "UAC / 安全输入模式 — 可直接点击或键入"
    const val WINDOWS_SECURE_PROMPT_SERVICE_REQUIRED_PILL_TEXT: String =
        "安全桌面 (UAC) — 请以系统服务 (VelaHostService) 运行以查看和控制"
    const val TRANSITIONING_PILL_TEXT: String = "正在切换桌面…"
    const val MAC_ACCESS_DENIED_MESSAGE: String = "请在远程 Mac 开启「屏幕共享」"
    const val WINDOWS_ACCESS_DENIED_MESSAGE: String = "请以系统服务安装 Vela 以支持远程解锁"

    fun isWindowsHost(hostOs: String?): Boolean =
        hostOs?.trim().equals("windows", ignoreCase = true)

    // WTS can report a locked session before the input desktop switches from Default.
    fun isWinlogonReady(desktop: DesktopStateV2Payload?): Boolean =
        desktop != null && (desktop.state == DesktopStateKind.LOCKED || desktop.state == DesktopStateKind.PRE_LOGON) &&
            desktop.desktopName.equals("Winlogon", ignoreCase = true)

    /**
     * Once a v2 host has provided authoritative `DesktopStateV2`, ignore trailing legacy
     * `ScreenLockState` updates (both `locked=true` and `locked=false`) so a `ScreenLockState(locked=false)`
     * emitted alongside `DesktopStateV2(SECURE_PROMPT)` or `TRANSITIONING` never wipes UAC state.
     */
    fun shouldIgnoreLegacyScreenLockState(
        supportsDesktopStateV2: Boolean,
        desktopStateV2: DesktopStateV2Payload?
    ): Boolean = supportsDesktopStateV2 && desktopStateV2 != null

    fun hostDisplayLabel(hostOs: String?): String =
        if (isWindowsHost(hostOs)) "Windows" else "Mac"

    fun unlockedToastText(hostOs: String?): String =
        "${hostDisplayLabel(hostOs)} 已解锁"

    fun unlockBarLabel(hostOs: String?, isPreLogon: Boolean): String {
        val label = hostDisplayLabel(hostOs)
        return if (isPreLogon) "$label 登录界面" else "$label 锁屏"
    }

    fun shouldAllowManualRfbUnlock(
        hostOs: String?,
        hasRfbCandidates: Boolean,
        hostSupportsDesktopStateV2: Boolean = false
    ): Boolean = !isWindowsHost(hostOs) && !hostSupportsDesktopStateV2 && hasRfbCandidates

    fun formatUnlockErrorMessage(errorCode: String?, message: String): String {
        val cleanMsg = message.trim()
        if (cleanMsg.isNotEmpty()) return cleanMsg
        return when (errorCode?.trim()?.lowercase(java.util.Locale.US)) {
            "auth_failed", "invalid_credentials", "wrong_password" -> "用户名或密码不正确，请重试"
            "screen_sharing_disabled", "access_denied" -> MAC_ACCESS_DENIED_MESSAGE
            "service_required", "not_supported" -> WINDOWS_ACCESS_DENIED_MESSAGE
            "timeout" -> "解锁验证超时，请重试"
            else -> "远程解锁失败，请检查凭据后重试"
        }
    }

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
                    showWindowsUserModeCard = true,
                    showAccessDeniedCard = true,
                    accessDeniedMessage = WINDOWS_ACCESS_DENIED_MESSAGE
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

    /**
     * Unified v2 desktop-state & unlock policy covering both macOS and Windows hosts:
     * - macOS with `ProtocolExtensionCapabilities.version >= 2 && supportsDesktopStateV2`:
     *   uses host-side loopback RFB over QUIC (`UnlockSessionRequest/Response` + `StillFrame (0x02)`),
     *   never opening direct TCP `:5900`.
     * - Legacy macOS (`!supportsDesktopStateV2`): falls back to direct `VelaRfbClient` (`:5900`).
     * - Windows `locked` / `pre_logon`: shows Unlock Bar (submitting via `UnlockSessionRequest` when
     *   `version >= 2`, falling back to legacy `TextCommit` on v1/legacy hosts).
     * - `secure_prompt` (Windows UAC / macOS SecurityAgent): non-blocking status pill, never password bar.
     * - `access_denied`: actionable OS-specific setup card.
     * - `transitioning`: frame-preserving transition pill (zero black flash).
     */
    fun resolveDesktopState(
        hostOs: String?,
        desktopState: DesktopStateV2Payload?,
        legacyLocked: Boolean,
        screenSharingAvailable: Boolean,
        hostProtocolExtVersion: Int,
        hostSupportsDesktopStateV2: Boolean
    ): LockScreenDecision {
        val isWin = isWindowsHost(hostOs)
        val useQuicUnlock = hostSupportsDesktopStateV2 && hostProtocolExtVersion >= 2

        if (desktopState == null) {
            if (!isWin && legacyLocked && useQuicUnlock) {
                return if (screenSharingAvailable) {
                    LockScreenDecision(
                        mode = LockScreenMode.MAC_QUIC_UNLOCK,
                        isLocked = true,
                        useMacRfb = false,
                        keepLiveStream = true,
                        canSendSas = false,
                        showWindowsUnlockBar = false,
                        showWindowsUserModeCard = false,
                        useQuicUnlockSession = true,
                        showUnlockBar = true
                    )
                } else {
                    LockScreenDecision(
                        mode = LockScreenMode.ACCESS_DENIED,
                        isLocked = true,
                        useMacRfb = false,
                        keepLiveStream = false,
                        canSendSas = false,
                        showWindowsUnlockBar = false,
                        showWindowsUserModeCard = false,
                        showAccessDeniedCard = true,
                        accessDeniedMessage = MAC_ACCESS_DENIED_MESSAGE
                    )
                }
            }
            val legacy = resolve(
                hostOs = hostOs,
                locked = legacyLocked,
                screenSharingAvailable = screenSharingAvailable
            )
            return if (isWin && useQuicUnlock && legacy.showWindowsUnlockBar) {
                // The legacy lock bit can precede the authoritative V2 desktop/capabilities.
                legacy.copy(canSendSas = false, showWindowsUnlockBar = false, showUnlockBar = false)
            } else {
                legacy
            }
        }

        return when (desktopState.state) {
            DesktopStateKind.INTERACTIVE -> LockScreenDecision(
                mode = LockScreenMode.UNLOCKED,
                isLocked = false,
                useMacRfb = false,
                keepLiveStream = true,
                canSendSas = false,
                showWindowsUnlockBar = false,
                showWindowsUserModeCard = false
            )

            DesktopStateKind.SECURE_PROMPT -> {
                val canCaptureUac = !isWin || desktopState.canCaptureSecureDesktop
                LockScreenDecision(
                    mode = LockScreenMode.SECURE_PROMPT,
                    isLocked = false,
                    useMacRfb = false,
                    keepLiveStream = true,
                    canSendSas = false,
                    showWindowsUnlockBar = false,
                    showWindowsUserModeCard = false,
                    showSecurePromptPill = true,
                    statusBannerText = if (canCaptureUac) {
                        SECURE_PROMPT_PILL_TEXT
                    } else {
                        WINDOWS_SECURE_PROMPT_SERVICE_REQUIRED_PILL_TEXT
                    }
                )
            }

            DesktopStateKind.ACCESS_DENIED -> LockScreenDecision(
                mode = LockScreenMode.ACCESS_DENIED,
                isLocked = true,
                useMacRfb = false,
                keepLiveStream = false,
                canSendSas = false,
                showWindowsUnlockBar = false,
                showWindowsUserModeCard = isWin,
                showAccessDeniedCard = true,
                accessDeniedMessage = if (isWin) WINDOWS_ACCESS_DENIED_MESSAGE else MAC_ACCESS_DENIED_MESSAGE
            )

            DesktopStateKind.TRANSITIONING -> LockScreenDecision(
                mode = LockScreenMode.TRANSITIONING,
                isLocked = false,
                useMacRfb = false,
                keepLiveStream = true,
                canSendSas = false,
                showWindowsUnlockBar = false,
                showWindowsUserModeCard = false,
                showTransitioningPill = true,
                statusBannerText = TRANSITIONING_PILL_TEXT
            )

            DesktopStateKind.LOCKED,
            DesktopStateKind.PRE_LOGON -> {
                val isPreLogon = desktopState.state == DesktopStateKind.PRE_LOGON
                if (isWin) {
                    val canOperate = desktopState.canCaptureSecureDesktop ||
                        desktopState.canSendSas ||
                        screenSharingAvailable
                    if (canOperate) {
                        val ready = !useQuicUnlock || isWinlogonReady(desktopState)
                        LockScreenDecision(
                            mode = LockScreenMode.WINDOWS_LIVE_SERVICE,
                            isLocked = true,
                            useMacRfb = false,
                            keepLiveStream = true,
                            canSendSas = desktopState.canSendSas || (!useQuicUnlock && screenSharingAvailable),
                            showWindowsUnlockBar = ready,
                            showWindowsUserModeCard = false,
                            useQuicUnlockSession = useQuicUnlock && ready,
                            isPreLogon = isPreLogon
                        )
                    } else {
                        LockScreenDecision(
                            mode = LockScreenMode.ACCESS_DENIED,
                            isLocked = true,
                            useMacRfb = false,
                            keepLiveStream = false,
                            canSendSas = false,
                            showWindowsUnlockBar = false,
                            showWindowsUserModeCard = true,
                            showAccessDeniedCard = true,
                            isPreLogon = isPreLogon,
                            accessDeniedMessage = WINDOWS_ACCESS_DENIED_MESSAGE
                        )
                    }
                } else {
                    if (useQuicUnlock) {
                        LockScreenDecision(
                            mode = LockScreenMode.MAC_QUIC_UNLOCK,
                            isLocked = true,
                            useMacRfb = false,
                            keepLiveStream = true,
                            canSendSas = false,
                            showWindowsUnlockBar = false,
                            showWindowsUserModeCard = false,
                            useQuicUnlockSession = true,
                            showUnlockBar = true,
                            isPreLogon = isPreLogon
                        )
                    } else {
                        LockScreenDecision(
                            mode = LockScreenMode.MAC_RFB,
                            isLocked = true,
                            useMacRfb = true,
                            keepLiveStream = false,
                            canSendSas = false,
                            showWindowsUnlockBar = false,
                            showWindowsUserModeCard = false,
                            isPreLogon = isPreLogon
                        )
                    }
                }
            }
        }
    }
}
