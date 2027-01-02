package app.vela.android.ui

import android.content.res.Configuration
import android.view.KeyCharacterMap
import android.view.KeyEvent
import app.vela.android.session.SessionBackGuard
import app.vela.android.session.SessionInputOwner
import app.vela.android.session.SessionInputOwnerInputs
import app.vela.android.session.SessionInputOwnerTracker
import app.vela.android.session.SessionInputOwnership
import app.vela.android.transport.DiscoveredVelaHost
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VelaTvSupportTest {

    @Test
    fun deviceFormFactorPolicyDistinguishesTvLeanbackAndCameraCapabilities() {
        val androidTv = DeviceFormFactorPolicy.resolve(
            uiModeType = Configuration.UI_MODE_TYPE_TELEVISION,
            hasTouchscreen = false,
            hasLeanback = true,
            hasCamera = false
        )
        assertTrue(androidTv.isTv)
        assertFalse(androidTv.hasTouchscreen)
        assertFalse(androidTv.hasCamera)
        assertFalse(androidTv.supportsCameraQrPairing)

        // Set-top box reporting normal UI mode but Leanback + no touchscreen still activates TV mode.
        val leanbackBox = DeviceFormFactorPolicy.resolve(
            uiModeType = Configuration.UI_MODE_TYPE_NORMAL,
            hasTouchscreen = false,
            hasLeanback = true,
            hasCamera = false
        )
        assertTrue(leanbackBox.isTv)
        assertFalse(leanbackBox.supportsCameraQrPairing)

        // TV with attached USB webcam still keeps camera-free TV pairing UX (supportsCameraQrPairing == false).
        val tvWithWebcam = DeviceFormFactorPolicy.resolve(
            uiModeType = Configuration.UI_MODE_TYPE_TELEVISION,
            hasTouchscreen = false,
            hasLeanback = true,
            hasCamera = true
        )
        assertTrue(tvWithWebcam.isTv)
        assertTrue(tvWithWebcam.hasCamera)
        assertFalse(tvWithWebcam.supportsCameraQrPairing)

        // Standard phone / tablet with touchscreen + camera stays in standard touch QR mode.
        val phone = DeviceFormFactorPolicy.resolve(
            uiModeType = Configuration.UI_MODE_TYPE_NORMAL,
            hasTouchscreen = true,
            hasLeanback = false,
            hasCamera = true
        )
        assertFalse(phone.isTv)
        assertTrue(phone.hasTouchscreen)
        assertTrue(phone.supportsCameraQrPairing)

        // Camera-less touchscreen tablet hides QR scanner without forcing TV overscan mode.
        val cameralessTablet = DeviceFormFactorPolicy.resolve(
            uiModeType = Configuration.UI_MODE_TYPE_NORMAL,
            hasTouchscreen = true,
            hasLeanback = false,
            hasCamera = false
        )
        assertFalse(cameralessTablet.isTv)
        assertTrue(cameralessTablet.hasTouchscreen)
        assertFalse(cameralessTablet.supportsCameraQrPairing)
    }

    @Test
    fun gamepadChordDetectorRequires600msBackPlusStartHoldAndNeverInterceptsSingleBack() {
        val detector = TvGamepadChordDetector(holdThresholdMs = 600L)

        // Single Back/Select press + release never arms or triggers (0ms passthrough for games).
        assertEquals(
            TvGamepadChordDetector.ChordResult.IDLE,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.BACK_OR_SELECT, isDown = true, nowMs = 1_000L)
        )
        assertFalse(detector.isArmed)
        assertEquals(
            TvGamepadChordDetector.ChordResult.IDLE,
            detector.pollHold(nowMs = 2_000L)
        )
        assertEquals(
            TvGamepadChordDetector.ChordResult.IDLE,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.BACK_OR_SELECT, isDown = false, nowMs = 2_100L)
        )

        // Pressing Back + Start arms, releasing before 600ms cancels cleanly.
        assertEquals(
            TvGamepadChordDetector.ChordResult.IDLE,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.BACK_OR_SELECT, isDown = true, nowMs = 3_000L)
        )
        assertEquals(
            TvGamepadChordDetector.ChordResult.ARMED,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.START, isDown = true, nowMs = 3_050L)
        )
        assertTrue(detector.isArmed)
        assertEquals(TvGamepadChordDetector.ChordResult.IDLE, detector.pollHold(nowMs = 3_649L))
        assertEquals(
            TvGamepadChordDetector.ChordResult.CANCELLED,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.START, isDown = false, nowMs = 3_649L)
        )
        assertFalse(detector.isArmed)
        assertEquals(TvGamepadChordDetector.ChordResult.IDLE, detector.pollHold(nowMs = 4_500L))

        // Holding both for >= 600ms triggers exactly once until released and re-pressed.
        assertEquals(
            TvGamepadChordDetector.ChordResult.ARMED,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.START, isDown = true, nowMs = 5_000L)
        )
        assertEquals(TvGamepadChordDetector.ChordResult.IDLE, detector.pollHold(nowMs = 5_599L))
        assertEquals(TvGamepadChordDetector.ChordResult.TRIGGERED, detector.pollHold(nowMs = 5_600L))
        assertFalse(detector.isArmed)
        // Subsequent poll/repeat while still held must not double-trigger.
        assertEquals(TvGamepadChordDetector.ChordResult.IDLE, detector.pollHold(nowMs = 6_500L))
        assertEquals(
            TvGamepadChordDetector.ChordResult.IDLE,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.START, isDown = true, nowMs = 6_600L)
        )

        // Release and re-press arms cleanly for the next toggle.
        assertEquals(
            TvGamepadChordDetector.ChordResult.IDLE,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.START, isDown = false, nowMs = 6_700L)
        )
        assertEquals(
            TvGamepadChordDetector.ChordResult.ARMED,
            detector.onKeyEvent(TvGamepadChordDetector.ChordKey.START, isDown = true, nowMs = 7_000L)
        )
        assertEquals(TvGamepadChordDetector.ChordResult.TRIGGERED, detector.pollHold(nowMs = 7_600L))

        // Keycode classification sanity
        assertEquals(
            TvGamepadChordDetector.ChordKey.BACK_OR_SELECT,
            TvGamepadChordDetector.classifyKeyCode(KeyEvent.KEYCODE_BUTTON_SELECT)
        )
        assertEquals(
            TvGamepadChordDetector.ChordKey.BACK_OR_SELECT,
            TvGamepadChordDetector.classifyKeyCode(KeyEvent.KEYCODE_BACK)
        )
        assertEquals(
            TvGamepadChordDetector.ChordKey.START,
            TvGamepadChordDetector.classifyKeyCode(KeyEvent.KEYCODE_BUTTON_START)
        )
        assertTrue(TvGamepadChordDetector.isTvMenuTriggerKey(KeyEvent.KEYCODE_MENU))
        assertTrue(TvGamepadChordDetector.isTvMenuTriggerKey(KeyEvent.KEYCODE_SETTINGS))
        assertTrue(TvGamepadChordDetector.isTvMenuTriggerKey(KeyEvent.KEYCODE_GUIDE))
        assertTrue(TvGamepadChordDetector.isTvMenuTriggerKey(KeyEvent.KEYCODE_INFO))
        assertFalse(TvGamepadChordDetector.isTvMenuTriggerKey(KeyEvent.KEYCODE_DPAD_CENTER))

        // Menu-key & gamepad-chord gates strictly protect phones/tablets while accepting 2.4G TV
        // remotes that expose KeyCharacterMap.ALPHA composite HID keyboard descriptors.
        assertFalse(
            TvGamepadChordDetector.shouldHandleTvMenuTrigger(
                isTvMode = false,
                isFromGamepad = false,
                keyCode = KeyEvent.KEYCODE_MENU,
                keyboardType = KeyCharacterMap.NUMERIC
            )
        )
        assertTrue(
            TvGamepadChordDetector.shouldHandleTvMenuTrigger(
                isTvMode = true,
                isFromGamepad = false,
                keyCode = KeyEvent.KEYCODE_MENU,
                keyboardType = KeyCharacterMap.ALPHA
            )
        )
        assertTrue(
            TvGamepadChordDetector.shouldHandleTvMenuTrigger(
                isTvMode = true,
                isFromGamepad = false,
                keyCode = KeyEvent.KEYCODE_MENU,
                keyboardType = KeyCharacterMap.NUMERIC
            )
        )
        assertFalse(
            TvGamepadChordDetector.shouldProcessTvGamepadChord(
                isTvMode = false,
                isFromGamepad = true
            )
        )
        assertTrue(
            TvGamepadChordDetector.shouldProcessTvGamepadChord(
                isTvMode = true,
                isFromGamepad = true
            )
        )
    }

    @Test
    fun sessionInputOwnerAndBackGuardIntegrateTvControlOverlayCleanly() {
        val tracker = SessionInputOwnerTracker(SessionInputOwner.REMOTE_CANVAS)
        var revokeCount = 0

        val ownerWhenTvOverlayOpen = tracker.update(
            SessionInputOwnerInputs(
                isRemoteCanvasAllowed = true,
                showTvSessionControl = true
            )
        ) { _, _ -> revokeCount++ }

        assertEquals(SessionInputOwner.MODAL_PANEL, ownerWhenTvOverlayOpen)
        assertFalse(ownerWhenTvOverlayOpen.allowsRemoteHardwareGamepad)
        assertFalse(ownerWhenTvOverlayOpen.allowsRemoteHardwareKeyboard)
        assertEquals(1, revokeCount)

        // Dismissing TV overlay returns cleanly to remote canvas ownership.
        val ownerAfterDismiss = tracker.update(
            SessionInputOwnerInputs(
                isRemoteCanvasAllowed = true,
                showTvSessionControl = false
            )
        ) { _, _ -> revokeCount++ }
        assertEquals(SessionInputOwner.REMOTE_CANVAS, ownerAfterDismiss)
        assertTrue(ownerAfterDismiss.allowsRemoteHardwareGamepad)
        assertEquals(1, revokeCount)

        // BackGuard on TV opens TV Session Control Overlay on first remote Back press (no double-back trap).
        assertEquals(
            SessionBackGuard.Action.OPEN_TV_SESSION_CONTROL,
            SessionBackGuard.decide(
                state = SessionBackGuard.State(
                    isTvMode = true,
                    isConnected = true,
                    showTvSessionControl = false
                ),
                nowMs = 1_000L,
                lastBackPressMs = 0L
            )
        )

        // BackGuard dismisses TV overlay when it is open.
        assertEquals(
            SessionBackGuard.Action.DISMISS_TV_SESSION_CONTROL,
            SessionBackGuard.decide(
                state = SessionBackGuard.State(
                    isTvMode = true,
                    isConnected = true,
                    showTvSessionControl = true
                ),
                nowMs = 1_500L,
                lastBackPressMs = 0L
            )
        )

        // Deeper modal sheets (e.g., Control Center) dismiss before the TV bar underneath.
        assertEquals(
            SessionBackGuard.Action.DISMISS_MORE_DRAWER,
            SessionBackGuard.decide(
                state = SessionBackGuard.State(
                    isTvMode = true,
                    isConnected = true,
                    showTvSessionControl = true,
                    showMoreSheet = true
                ),
                nowMs = 2_000L,
                lastBackPressMs = 0L
            )
        )

        // Phone/tablet non-TV BackGuard keeps exact existing double-back behavior.
        assertEquals(
            SessionBackGuard.Action.WARN_PRESS_BACK_AGAIN,
            SessionBackGuard.decide(
                state = SessionBackGuard.State(
                    isTvMode = false,
                    isConnected = true
                ),
                nowMs = 1_000L,
                lastBackPressMs = 0L
            )
        )
        assertEquals(
            SessionBackGuard.Action.DISCONNECT_AND_EXIT,
            SessionBackGuard.decide(
                state = SessionBackGuard.State(
                    isTvMode = false,
                    isConnected = true
                ),
                nowMs = 1_800L,
                lastBackPressMs = 1_000L
            )
        )
        assertEquals(
            SessionInputOwner.MODAL_PANEL,
            SessionInputOwnership.resolve(
                SessionInputOwnerInputs(isRemoteCanvasAllowed = true, showTvSessionControl = true)
            )
        )
    }

    @Test
    fun cameraFreePairingBuilderPreFillsMdnsHostAndSupportsJsonFallback() {
        val discovered = DiscoveredVelaHost(
            serviceName = "Studio-Win11",
            hostName = "Studio-Win11",
            lanIp = "192.168.1.42",
            tailscaleIp = "100.64.0.12",
            port = 47890,
            fingerprintPrefix = "0123456789abcdef",
            fullFingerprint = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            hostOs = "windows"
        )

        // One-time verification code strips 4-char group spaces & hyphens and lowercases.
        val tokenPayload = CameraFreePairingBuilder.buildPayload(discovered, "  A1B2 c3d4-E5F6 0718  ")
        assertNotNull(tokenPayload)
        assertEquals("Studio-Win11", tokenPayload!!.name)
        assertEquals("192.168.1.42", tokenPayload.lanIp)
        assertEquals("100.64.0.12", tokenPayload.tailscaleIp)
        assertEquals(47890, tokenPayload.port)
        assertEquals(discovered.fullFingerprint, tokenPayload.fingerprint)
        assertEquals("windows", tokenPayload.hostOs)
        assertEquals("a1b2c3d4e5f60718", tokenPayload.pairingToken)

        // Fingerprint tail-8 helper requires full 64-hex SHA-256 (rejecting 16-hex legacy prefixes).
        assertEquals(
            "89AB CDEF",
            CameraFreePairingBuilder.formatFingerprintTail8(discovered.fullFingerprint)
        )
        assertNull(CameraFreePairingBuilder.formatFingerprintTail8(discovered.fingerprintPrefix))
        assertNull(CameraFreePairingBuilder.formatFingerprintTail8("abc123"))

        // Full pasted JSON pairing info parses directly.
        val jsonInput = """{"v":1,"name":"Mac-Mini","lan":"192.168.1.88","port":47890,"fp":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","os":"macos","pairing_token":"TOK-123"}"""
        val jsonPayload = CameraFreePairingBuilder.buildPayload(discovered, jsonInput)
        assertNotNull(jsonPayload)
        assertEquals("Mac-Mini", jsonPayload!!.name)
        assertEquals("192.168.1.88", jsonPayload.lanIp)
        assertEquals("TOK-123", jsonPayload.pairingToken)

        // Blank, control-char token, or host with zero endpoints fail closed.
        assertNull(CameraFreePairingBuilder.buildPayload(discovered, "   "))
        assertNull(CameraFreePairingBuilder.buildPayload(discovered, "----"))
        assertNull(CameraFreePairingBuilder.buildPayload(discovered, "bad\u0007token"))
        val emptyHost = discovered.copy(lanIp = "", tailscaleIp = "")
        assertNull(CameraFreePairingBuilder.buildPayload(emptyHost, "a1b2 c3d4"))
    }
}
