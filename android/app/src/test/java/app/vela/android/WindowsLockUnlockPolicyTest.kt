package app.vela.android

import android.view.KeyEvent
import android.view.Surface
import app.vela.android.input.HardwareInputMapper
import app.vela.android.input.MacModifiers
import app.vela.android.session.DesktopStateKind
import app.vela.android.session.DesktopStateV2Payload
import app.vela.android.session.HostSessionSlot
import app.vela.android.session.HostSessionSpec
import app.vela.android.session.HostSessionTransport
import app.vela.android.session.LockScreenMode
import app.vela.android.session.SessionControlParser
import app.vela.android.session.WindowsLockUnlockPolicy
import app.vela.android.transport.VelaNativeBridge
import app.vela.android.transport.VelaNativeCallback
import app.vela.android.transport.VelaNativeClient
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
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
        assertFalse(
            WindowsLockUnlockPolicy.shouldAllowManualRfbUnlock(
                hostOs = "macos",
                hasRfbCandidates = true,
                hostSupportsDesktopStateV2 = true
            )
        )
    }

    @Test
    fun parsesDesktopStateV2AllStatesAndUnlockSessionResponseCleanly() {
        val preLogon = SessionControlParser.parseDesktopStateV2(
            JSONObject(
                """
                {
                  "session_id": 1,
                  "desktop_epoch": 9,
                  "state": "pre_logon",
                  "desktop_name": "Winlogon",
                  "can_capture_secure_desktop": true,
                  "can_inject_secure_desktop": true,
                  "can_send_sas": true,
                  "input_frozen": false,
                  "requires_user_action": false,
                  "suggested_username": "chenm"
                }
                """.trimIndent()
            )
        )
        assertEquals(DesktopStateKind.PRE_LOGON, preLogon.state)
        assertEquals(1L, preLogon.sessionId)
        assertEquals(9L, preLogon.desktopEpoch)
        assertEquals("chenm", preLogon.suggestedUsername)
        assertTrue(preLogon.canCaptureSecureDesktop)
        assertTrue(preLogon.canInjectSecureDesktop)
        assertTrue(preLogon.canSendSas)
        assertFalse(preLogon.requiresUserAction)

        val securePrompt = SessionControlParser.parseDesktopStateV2(
            JSONObject("""{"session_id":2,"desktop_epoch":10,"state":"secure_prompt","can_capture_secure_desktop":true,"can_send_sas":true}""")
        )
        assertEquals(DesktopStateKind.SECURE_PROMPT, securePrompt.state)

        val accessDenied = SessionControlParser.parseDesktopStateV2(
            JSONObject("""{"session_id":2,"desktop_epoch":11,"state":"access_denied"}""")
        )
        assertEquals(DesktopStateKind.ACCESS_DENIED, accessDenied.state)
        assertTrue(accessDenied.requiresUserAction)

        val transitioning = SessionControlParser.parseDesktopStateV2(
            JSONObject("""{"session_id":2,"desktop_epoch":12,"state":"transitioning"}""")
        )
        assertEquals(DesktopStateKind.TRANSITIONING, transitioning.state)

        val respRejected = SessionControlParser.parseUnlockSessionResponse(
            JSONObject("""{"request_id":42,"accepted":false,"error_code":"auth_failed","message":"bad password"}""")
        )
        assertEquals(42, respRejected.requestId)
        assertFalse(respRejected.accepted)
        assertEquals("auth_failed", respRejected.errorCode)
        assertEquals("bad password", respRejected.message)

        val respAccepted = SessionControlParser.parseUnlockSessionResponse(
            JSONObject("""{"request_id":43,"accepted":true}""")
        )
        assertEquals(43, respAccepted.requestId)
        assertTrue(respAccepted.accepted)
        assertNull(respAccepted.errorCode)
        assertEquals("", respAccepted.message)
    }

    @Test
    fun windowsV2WaitsForWinlogonAndOffersOnlyAdvertisedSas() {
        val waiting = SessionControlParser.parseDesktopStateV2(
            JSONObject("""{"state":"locked","desktop_name":"Default","can_send_sas":true,"can_capture_secure_desktop":true}""")
        )
        fun resolve(state: DesktopStateV2Payload?) = WindowsLockUnlockPolicy.resolveDesktopState(
            "windows", state, legacyLocked = true, screenSharingAvailable = true,
            hostProtocolExtVersion = 2, hostSupportsDesktopStateV2 = true
        )
        val wake = resolve(waiting)
        assertTrue(wake.isLocked && wake.keepLiveStream && wake.canSendSas)
        assertFalse(wake.showUnlockBar)
        assertFalse(wake.showWindowsUnlockBar)
        assertFalse(wake.useQuicUnlockSession)
        for (state in listOf(null, waiting.copy(canSendSas = false), waiting.copy(desktopName = "", canSendSas = false))) {
            val blocked = resolve(state)
            assertFalse(blocked.canSendSas)
            assertFalse(blocked.showUnlockBar)
            assertFalse(blocked.useQuicUnlockSession)
        }
        val winlogon = resolve(SessionControlParser.parseDesktopStateV2(
            JSONObject("""{"state":"locked","desktop_name":" WinLogon ","can_send_sas":true,"can_capture_secure_desktop":true}""")
        ))
        assertTrue(winlogon.showUnlockBar && winlogon.useQuicUnlockSession && winlogon.canSendSas)
        assertFalse(resolve(waiting.copy(desktopName = "Winlogon-old")).showUnlockBar)
        assertFalse(resolve(waiting.copy(desktopName = "Winlogon", canSendSas = false)).canSendSas)
        assertFalse(resolve(waiting.copy(state = DesktopStateKind.SECURE_PROMPT)).showUnlockBar)
        assertTrue(WindowsLockUnlockPolicy.resolveDesktopState("macos", waiting, true, true, 2, true).showUnlockBar)
        assertTrue(WindowsLockUnlockPolicy.resolveDesktopState("windows", waiting, true, true, 1, true).showUnlockBar)
    }

    @Test
    fun unifiedV2LockPolicyRoutesMacOsAndWindowsOverQuicAndPreservesLegacyFallback() {
        val preLogonPayload = DesktopStateV2Payload(
            sessionId = 1,
            desktopEpoch = 2,
            state = DesktopStateKind.PRE_LOGON,
            desktopName = "Winlogon",
            canCaptureSecureDesktop = true,
            canSendSas = true,
            suggestedUsername = "chenm"
        )

        // 1. Modern macOS (v2 + supportsDesktopStateV2): primary path is QUIC UnlockSessionRequest (NO direct :5900 RFB!)
        val macV2 = WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = "macos",
            desktopState = preLogonPayload,
            legacyLocked = true,
            screenSharingAvailable = true,
            hostProtocolExtVersion = 2,
            hostSupportsDesktopStateV2 = true
        )
        assertEquals(LockScreenMode.MAC_QUIC_UNLOCK, macV2.mode)
        assertTrue(macV2.isLocked)
        assertTrue(macV2.useQuicUnlockSession)
        assertFalse(macV2.useMacRfb)
        assertTrue(macV2.keepLiveStream)
        assertTrue(macV2.showUnlockBar)
        assertTrue(macV2.isPreLogon)

        // 2. Legacy macOS (no DesktopStateV2): falls back to direct Apple RFB :5900
        val macLegacy = WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = "macos",
            desktopState = null,
            legacyLocked = true,
            screenSharingAvailable = true,
            hostProtocolExtVersion = 1,
            hostSupportsDesktopStateV2 = false
        )
        assertEquals(LockScreenMode.MAC_RFB, macLegacy.mode)
        assertTrue(macLegacy.useMacRfb)
        assertFalse(macLegacy.useQuicUnlockSession)

        // 3. Modern Windows (v2 + pre_logon): Unlock Bar + UnlockSessionRequest over QUIC
        val winV2 = WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = "windows",
            desktopState = preLogonPayload,
            legacyLocked = true,
            screenSharingAvailable = true,
            hostProtocolExtVersion = 2,
            hostSupportsDesktopStateV2 = true
        )
        assertEquals(LockScreenMode.WINDOWS_LIVE_SERVICE, winV2.mode)
        assertTrue(winV2.showWindowsUnlockBar)
        assertTrue(winV2.useQuicUnlockSession)
        assertTrue(winV2.canSendSas)
        assertTrue(winV2.isPreLogon)

        // 4. Legacy Windows (v1): Unlock Bar falls back to TextCommit (!useQuicUnlockSession)
        val winV1 = WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = "windows",
            desktopState = preLogonPayload.copy(state = DesktopStateKind.LOCKED),
            legacyLocked = true,
            screenSharingAvailable = true,
            hostProtocolExtVersion = 1,
            hostSupportsDesktopStateV2 = true
        )
        assertEquals(LockScreenMode.WINDOWS_LIVE_SERVICE, winV1.mode)
        assertTrue(winV1.showWindowsUnlockBar)
        assertFalse(winV1.useQuicUnlockSession)

        // 5. secure_prompt (UAC / macOS SecurityAgent): non-blocking pill, NO password bar!
        for (os in listOf("windows", "macos")) {
            val uac = WindowsLockUnlockPolicy.resolveDesktopState(
                hostOs = os,
                desktopState = DesktopStateV2Payload(
                    state = DesktopStateKind.SECURE_PROMPT,
                    canCaptureSecureDesktop = true
                ),
                legacyLocked = false,
                screenSharingAvailable = true,
                hostProtocolExtVersion = 2,
                hostSupportsDesktopStateV2 = true
            )
            assertEquals(LockScreenMode.SECURE_PROMPT, uac.mode)
            assertFalse(uac.isLocked)
            assertFalse(uac.showUnlockBar)
            assertFalse(uac.showWindowsUnlockBar)
            assertFalse(uac.showAccessDeniedCard)
            assertTrue(uac.showSecurePromptPill)
            assertTrue(uac.keepLiveStream)
            assertEquals(WindowsLockUnlockPolicy.SECURE_PROMPT_PILL_TEXT, uac.statusBannerText)
        }

        // 5b. Windows user-mode secure_prompt (canCaptureSecureDesktop=false): honest non-blocking service hint
        val winUserModeUac = WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = "windows",
            desktopState = DesktopStateV2Payload(
                state = DesktopStateKind.SECURE_PROMPT,
                canCaptureSecureDesktop = false
            ),
            legacyLocked = false,
            screenSharingAvailable = false,
            hostProtocolExtVersion = 2,
            hostSupportsDesktopStateV2 = true
        )
        assertEquals(LockScreenMode.SECURE_PROMPT, winUserModeUac.mode)
        assertFalse(winUserModeUac.isLocked)
        assertFalse(winUserModeUac.showUnlockBar)
        assertFalse(winUserModeUac.showAccessDeniedCard)
        assertTrue(winUserModeUac.showSecurePromptPill)
        assertEquals(
            WindowsLockUnlockPolicy.WINDOWS_SECURE_PROMPT_SERVICE_REQUIRED_PILL_TEXT,
            winUserModeUac.statusBannerText
        )

        // Trailing legacy ScreenLockState (including locked=false) must never clobber authoritative DesktopStateV2
        assertTrue(
            WindowsLockUnlockPolicy.shouldIgnoreLegacyScreenLockState(
                supportsDesktopStateV2 = true,
                desktopStateV2 = DesktopStateV2Payload(
                    state = DesktopStateKind.SECURE_PROMPT,
                    canCaptureSecureDesktop = true
                )
            )
        )
        assertFalse(
            WindowsLockUnlockPolicy.shouldIgnoreLegacyScreenLockState(
                supportsDesktopStateV2 = true,
                desktopStateV2 = null
            )
        )
        assertFalse(
            WindowsLockUnlockPolicy.shouldIgnoreLegacyScreenLockState(
                supportsDesktopStateV2 = false,
                desktopStateV2 = DesktopStateV2Payload(state = DesktopStateKind.SECURE_PROMPT)
            )
        )

        // 6. access_denied: OS-specific actionable remediation card
        val macDenied = WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = "macos",
            desktopState = DesktopStateV2Payload(state = DesktopStateKind.ACCESS_DENIED),
            legacyLocked = true,
            screenSharingAvailable = false,
            hostProtocolExtVersion = 2,
            hostSupportsDesktopStateV2 = true
        )
        assertEquals(LockScreenMode.ACCESS_DENIED, macDenied.mode)
        assertTrue(macDenied.showAccessDeniedCard)
        assertEquals(WindowsLockUnlockPolicy.MAC_ACCESS_DENIED_MESSAGE, macDenied.accessDeniedMessage)

        val winDenied = WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = "windows",
            desktopState = DesktopStateV2Payload(state = DesktopStateKind.ACCESS_DENIED),
            legacyLocked = true,
            screenSharingAvailable = false,
            hostProtocolExtVersion = 2,
            hostSupportsDesktopStateV2 = true
        )
        assertEquals(LockScreenMode.ACCESS_DENIED, winDenied.mode)
        assertTrue(winDenied.showAccessDeniedCard)
        assertEquals(WindowsLockUnlockPolicy.WINDOWS_ACCESS_DENIED_MESSAGE, winDenied.accessDeniedMessage)

        // 7. transitioning: frame-preserving subtle pill (zero black flash)
        val trans = WindowsLockUnlockPolicy.resolveDesktopState(
            hostOs = "windows",
            desktopState = DesktopStateV2Payload(state = DesktopStateKind.TRANSITIONING),
            legacyLocked = false,
            screenSharingAvailable = true,
            hostProtocolExtVersion = 2,
            hostSupportsDesktopStateV2 = true
        )
        assertEquals(LockScreenMode.TRANSITIONING, trans.mode)
        assertFalse(trans.isLocked)
        assertTrue(trans.keepLiveStream)
        assertTrue(trans.showTransitioningPill)
        assertEquals(WindowsLockUnlockPolicy.TRANSITIONING_PILL_TEXT, trans.statusBannerText)
    }

    @Test
    fun nativeClientEmitsProtocolExtensionV2AndUnlockSessionRequestJson() {
        var lastJson = ""
        val bridge = object : VelaNativeBridge {
            override fun connect(
                endpoints: Array<String>,
                pinnedFingerprint: String,
                p2pEndpointId: String,
                p2pEnabled: Boolean,
                customRelayUrl: String,
                callback: VelaNativeCallback
            ): Long = 1L
            override fun sendControlJson(handle: Long, jsonBytes: ByteArray): Boolean {
                lastJson = String(jsonBytes, Charsets.UTF_8)
                return true
            }
            override fun sendFile(handle: Long, transferId: Long, filePath: String): Boolean = true
            override fun setDownloadDir(handle: Long, dirPath: String): Boolean = true
            override fun attachVideoSurface(handle: Long, surface: Surface): Boolean = true
            override fun detachVideoSurface(handle: Long) {}
            override fun sendFastInput(
                handle: Long, op: Int, flags: Int, aux: Int,
                f0: Float, f1: Float, f2: Float, f3: Float, f4: Float
            ): Boolean = true
            override fun rebindNetwork(handle: Long): Boolean = true
            override fun pollNdkTelemetry(handle: Long): LongArray? = null
            override fun disconnect(handle: Long) {}
        }
        val noopCb = object : VelaNativeCallback {
            override fun onConnected(remoteAddr: String, fingerprintHex: String) {}
            override fun onDisconnected(reason: String) {}
            override fun onError(error: String) {}
            override fun onControlJson(json: String) {}
            override fun onVideoFrame(gopId: Int, frameId: Int, ptsUs: Long, width: Int, height: Int, codec: Int, flags: Int, payload: ByteArray) {}
            override fun onStillFrame(gopId: Int, frameId: Int, width: Int, height: Int, format: Int, payload: ByteArray) {}
        }
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("127.0.0.1:47890"), "", noopCb))

        // Default ProtocolExtensionCapabilities advertises v5 + desktop_state_v2 + display_geometry_v2
        assertTrue(client.sendProtocolExtensionCapabilities())
        val caps = JSONObject(lastJson).getJSONObject("ProtocolExtensionCapabilities")
        assertEquals(VelaNativeClient.PROTOCOL_EXTENSION_VERSION_V5, caps.getInt("version"))
        assertTrue(caps.getBoolean("supports_desktop_state_v2"))
        assertTrue(caps.getBoolean("supports_display_geometry_v2"))

        // UnlockSessionRequest wire format matches Rust ControlMessage::UnlockSessionRequest (64)
        assertTrue(
            client.sendUnlockSessionRequest(
                requestId = 7,
                username = "chenm",
                secret = "test-secret",
                autoSubmit = true
            )
        )
        val req = JSONObject(lastJson).getJSONObject("UnlockSessionRequest")
        assertEquals(7, req.getInt("request_id"))
        assertEquals("chenm", req.getString("username"))
        assertEquals("test-secret", req.getString("secret"))
        assertTrue(req.getBoolean("auto_submit"))
        client.disconnect()
    }

    @Test
    fun windowsV2LockedWithInputFrozenStillExposesUnlockBarAndAllowsCredentialDelivery() {
        for (state in listOf(DesktopStateKind.LOCKED, DesktopStateKind.PRE_LOGON)) {
            val payload = SessionControlParser.parseDesktopStateV2(
                JSONObject(
                    """
                    {
                      "session_id": 1,
                      "desktop_epoch": 3,
                      "state": "${state.wireValue}",
                      "desktop_name": "Winlogon",
                      "can_capture_secure_desktop": true,
                      "can_send_sas": true,
                      "input_frozen": true,
                      "suggested_username": "alice"
                    }
                    """.trimIndent()
                )
            )
            assertTrue(payload.inputFrozen)

            val decision = WindowsLockUnlockPolicy.resolveDesktopState(
                hostOs = "windows",
                desktopState = payload,
                legacyLocked = true,
                screenSharingAvailable = true,
                hostProtocolExtVersion = 2,
                hostSupportsDesktopStateV2 = true
            )
            assertEquals(LockScreenMode.WINDOWS_LIVE_SERVICE, decision.mode)
            assertTrue(decision.isLocked)
            assertTrue(decision.canSendSas)
            assertTrue(decision.showWindowsUnlockBar)
            assertTrue(decision.showUnlockBar)
            assertTrue(decision.useQuicUnlockSession)

            val noopTransport = object : HostSessionTransport<String> {
                override fun attachVideoSurface(surface: String): Boolean = true
                override fun detachVideoSurface() {}
                override fun sendVideoStreamControl(paused: Boolean): Boolean = true
                override fun sendDisplayTarget(target: String): Boolean = true
                override fun sendAudioControl(enabled: Boolean): Boolean = true
                override fun sendAudioMicControl(micEnabled: Boolean): Boolean = true
                override fun requestKeyframe(): Boolean = true
                override fun sendPing(tsUs: Long): Boolean = true
                override fun sendDisconnect(): Boolean = true
                override fun disconnect() {}
            }
            val slot = HostSessionSlot(
                hostId = "win-1",
                spec = HostSessionSpec(hostId = "win-1", hostName = "WinPC", hostOs = "windows"),
                transport = noopTransport
            ).apply {
                remoteLocked = true
                supportsDesktopStateV2 = true
                protocolExtensionVersion = 2
                desktopStateV2 = payload
            }

            // input_frozen=true on Winlogon MUST NOT block UnlockSessionRequest delivery.
            assertTrue(
                BiometricUnlockGate.canDeliverUnlockedCredential(
                    targetHostId = "win-1",
                    targetSlot = slot,
                    activeHostId = "win-1",
                    currentSlotForTarget = slot,
                    isRemoteLockedUi = decision.isLocked,
                    intentionalDisconnect = false,
                    isFinishing = false,
                    isDestroyed = false
                )
            )

            // Default desktop (not yet Winlogon) MUST still block UnlockSessionRequest delivery.
            slot.desktopStateV2 = payload.copy(desktopName = "Default")
            assertFalse(
                BiometricUnlockGate.canDeliverUnlockedCredential(
                    targetHostId = "win-1",
                    targetSlot = slot,
                    activeHostId = "win-1",
                    currentSlotForTarget = slot,
                    isRemoteLockedUi = decision.isLocked,
                    intentionalDisconnect = false,
                    isFinishing = false,
                    isDestroyed = false
                )
            )
        }
    }
}
