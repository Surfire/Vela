package app.vela.android.session

import app.vela.android.input.ChordedSecondaryRole
import app.vela.android.input.GamepadDeviceDescriptor
import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.GamepadHardwareProfile
import app.vela.android.input.GamepadTargetKind
import app.vela.android.input.GesturePreset
import app.vela.android.input.HardwareGamepadConfig
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.service.KeepaliveHealthStatus
import app.vela.android.ui.VirtualGamepadConfig
import app.vela.android.ui.VirtualGamepadGlyphStyle
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionStateStoreTest {

    @Test
    fun connectionReconnectAndRoamingLifecycleTransitions() {
        val store = SessionStateStore()
        store.initialize(
            hostName = "Studio Mac",
            hostOs = "macos",
            directTouchMode = true,
            remoteAudioEnabled = true,
            preferredRefreshHz = 0,
            displayPlacement = "right",
            clientCursorEnabled = true,
            videoColorMode = "auto",
            swapCtrlAndCmd = true,
            telemetryHudEnabled = true,
            isPortrait = false
        )

        assertEquals("Studio Mac", store.current.hostName)
        assertTrue(store.current.directTouchMode)
        assertTrue(store.current.swapCtrlAndCmd)
        assertTrue(store.current.telemetryHudEnabled)
        assertFalse(store.current.isPortrait)

        store.onConnected(remoteAddr = "192.168.1.42:47890", connectedLabel = "已连接 · 局域网直连")
        assertTrue(store.current.isConnected)
        assertFalse(store.current.isReconnecting)
        assertFalse(store.current.reconnectExhausted)
        assertEquals("192.168.1.42:47890", store.current.connectedAddr)

        store.onFirstFrameRendered()
        assertTrue(store.current.hasFirstFrame)

        store.onVideoStatsUpdated(fps = 120, stillActive = false)
        assertEquals(120, store.current.liveFps)
        assertEquals(120, store.current.telemetry.clientFps)
        assertFalse(store.current.liveStillActive)

        store.onPathLabelRefreshed("p2p-direct:node123")
        assertEquals("p2p-direct:node123", store.current.connectedAddr)

        store.onDisconnected()
        assertFalse(store.current.isConnected)
        assertFalse(store.current.hasFirstFrame)

        store.onAutoReconnectScheduled(attempt = 2, maxAttempts = 5)
        assertTrue(store.current.isReconnecting)
        assertFalse(store.current.reconnectExhausted)
        assertTrue(store.current.statusText.contains("2/5"))

        store.onAutoReconnectExhausted()
        assertFalse(store.current.isReconnecting)
        assertTrue(store.current.reconnectExhausted)

        store.onNetworkRoamingReconnect("已切至 Wi-Fi", clearError = true)
        assertTrue(store.current.isReconnecting)
        assertFalse(store.current.reconnectExhausted)
        assertEquals("", store.current.lastError)

        store.onManualReconnectStarted()
        assertTrue(store.current.isReconnecting)
        assertEquals("正在重新连接…", store.current.statusText)
    }

    @Test
    fun parsesPongAndComputesClientRttAndP95AcrossWindow() {
        val store = SessionStateStore()
        store.onConnected("192.168.1.42:47890", "已连接")

        // Feed 20 Pong samples with RTTs 5.0ms..24.0ms (measured via client clock nowUs - tsUs)
        for (i in 1..20) {
            val sentUs = 1_000_000L * i
            val rttMs = 4 + i // 5ms..24ms
            val nowUs = sentUs + rttMs * 1_000L
            val json = JSONObject()
                .put("ts_us", sentUs)
                .put("rtt_us", 99_000L) // client clock should be preferred when ts_us matches
                .put("fps", 118)
                .put("bitrate_kbps", 14_500)
            val parsed = SessionControlParser.parsePong(json)
            store.onPongReceived(parsed, nowUs)
        }

        val t = store.current.telemetry
        assertEquals(20, t.sampleCount)
        assertEquals(24.0f, t.rttMs, 0.01f)
        // Nearest-rank p95 of 20 sorted values (5..24) -> index ceil(20 * 0.95) - 1 = 18 -> 23.0ms
        assertEquals(23.0f, t.p95RttMs, 0.01f)
        assertEquals(118, t.hostFps)
        assertEquals(14_500, t.bitrateKbps)
        assertEquals("14.5 Mbps", t.formattedBitrate)

        // Fallback to host rtt_us when ts_us is 0
        val fallbackJson = JSONObject()
            .put("ts_us", 0L)
            .put("rtt_us", 12_500L)
            .put("fps", 60)
            .put("bitrate_kbps", 850)
        store.onPongReceived(SessionControlParser.parsePong(fallbackJson), nowUs = 99_000_000L)
        assertEquals(12.5f, store.current.telemetry.rttMs, 0.01f)
        assertEquals("850 kbps", store.current.telemetry.formattedBitrate)
    }

    @Test
    fun parsesAndLifecycleManagesAxInspectResponse() {
        val store = SessionStateStore()
        store.onConnected("192.168.1.42:47890", "已连接")

        val payload = JSONObject()
            .put("role", "AXTextArea")
            .put("title", "Editor")
            .put("text", "fn main() {}")
            .put("actions", JSONArray(listOf("AXPress", "AXShowMenu", "  ")))
        val parsed = SessionControlParser.parseAxInspectResponse(payload)
        assertTrue(parsed.hasContent)
        assertEquals("AXTextArea", parsed.role)
        assertEquals("Editor", parsed.title)
        assertEquals("fn main() {}", parsed.text)
        assertEquals(listOf("AXPress", "AXShowMenu"), parsed.actions)

        store.onAxInspectReceived(parsed)
        assertNotNull(store.current.axInspectSnapshot)
        assertEquals("AXTextArea", store.current.axInspectSnapshot?.role)

        // Disconnect automatically clears stale AX inspect overlay
        store.onDisconnected()
        assertNull(store.current.axInspectSnapshot)

        // Empty AX payload must not open an empty card
        val empty = SessionControlParser.parseAxInspectResponse(JSONObject())
        assertFalse(empty.hasContent)
        store.onAxInspectReceived(empty)
        assertNull(store.current.axInspectSnapshot)
    }

    @Test
    fun thermalFileOfferAndDockTransitionsStayConsistent() {
        val store = SessionStateStore()

        store.onThermalThrottleChanged(true)
        assertTrue(store.current.thermalThrottled)
        assertTrue(store.current.telemetry.thermalThrottled)
        store.onThermalThrottleChanged(false)
        assertFalse(store.current.thermalThrottled)
        assertFalse(store.current.telemetry.thermalThrottled)

        // Collapsing dock must also close shortcut strip
        store.setShowShortcutStrip(true)
        assertTrue(store.current.showShortcutStrip)
        store.setDockExpanded(false)
        assertFalse(store.current.dockExpanded)
        assertFalse(store.current.showShortcutStrip)

        // Incoming file offer clears only on matching transferId
        val offer = PendingIncomingFileOffer(transferId = 42L, filename = "report.pdf", sizeBytes = 2048L)
        store.onIncomingFileOffer(offer)
        assertEquals(offer, store.current.pendingIncomingFileOffer)
        store.clearIncomingFileOffer(transferId = 99L)
        assertEquals(offer, store.current.pendingIncomingFileOffer)
        store.clearIncomingFileOffer(transferId = 42L)
        assertNull(store.current.pendingIncomingFileOffer)
    }

    @Test
    fun negotiatedHdrColorSpaceResetsOnSdrDisplayChangedAndLifecycleTransitions() {
        val store = SessionStateStore()
        store.onConnected("192.168.1.42:47890", "已连接")
        store.onDisplayColorSpaceChanged("bt2020", "pq")
        assertEquals("bt2020", store.current.negotiatedColorPrimaries)
        assertEquals("pq", store.current.negotiatedColorTransfer)

        // Switching to an SDR / legacy display (null/null) clears HDR state cleanly
        store.onDisplayColorSpaceChanged(null, null)
        assertNull(store.current.negotiatedColorPrimaries)
        assertNull(store.current.negotiatedColorTransfer)

        // Disconnect clears HDR state
        store.onDisplayColorSpaceChanged("bt2020", "hlg")
        store.onDisconnected()
        assertNull(store.current.negotiatedColorPrimaries)
        assertNull(store.current.negotiatedColorTransfer)

        // Connection error clears HDR state
        store.onDisplayColorSpaceChanged("bt2020", "pq")
        store.onConnectionError("timeout")
        assertNull(store.current.negotiatedColorPrimaries)
        assertNull(store.current.negotiatedColorTransfer)

        // Fresh onConnected starts with clean SDR default (no stale HDR from prior session)
        store.onDisplayColorSpaceChanged("display_p3", "pq")
        store.onConnected("192.168.1.50:47890", "已连接")
        assertNull(store.current.negotiatedColorPrimaries)
        assertNull(store.current.negotiatedColorTransfer)
    }

    @Test
    fun authRejectionClassifierAndStoreStopReconnectWithClearGuidance() {
        assertTrue(SessionDisconnectClassifier.isAuthRejected("unauthorized peer: host rejected connection (401: unauthorized)"))
        assertTrue(SessionDisconnectClassifier.isAuthRejected("401: client_upgrade_required_v0_5"))
        assertFalse(SessionDisconnectClassifier.isAuthRejected("QUIC read error: connection lost"))

        val noTokenMsg = SessionDisconnectClassifier.formatAuthRejectedMessage("401: unauthorized", hadPairingToken = false)
        assertTrue(noTokenMsg.contains("扫描") && noTokenMsg.contains("二维码"))
        val expiredTokenMsg = SessionDisconnectClassifier.formatAuthRejectedMessage("401: unauthorized", hadPairingToken = true)
        assertTrue(expiredTokenMsg.contains("令牌") && expiredTokenMsg.contains("二维码"))

        val store = SessionStateStore()
        store.onConnected("192.168.1.62:47890", "已连接")
        store.onAuthRejected(noTokenMsg)
        assertFalse(store.current.isConnected)
        assertFalse(store.current.isReconnecting)
        assertTrue(store.current.reconnectExhausted)
        assertTrue(store.current.authRejected)
        assertEquals(noTokenMsg, store.current.statusText)

        store.onManualReconnectStarted()
        assertFalse(store.current.authRejected)
    }

    @Test
    fun connectionErrorDisconnectAuthRejectionAndHostSwitchClearCrossHostLeaks() {
        val store = SessionStateStore()
        store.onConnected("192.168.1.42:47890", "已连接")
        store.onFirstFrameRendered()
        val offerA = PendingIncomingFileOffer(transferId = 77L, filename = "host_a.zip", sizeBytes = 4096L)
        store.onIncomingFileOffer(offerA)
        store.setVoiceCapsuleText("echo hello from host A")
        store.setListeningVoice(true)
        store.setFocusNotice(FocusBorrowNotice("Mac 正在使用中", 0.5f, 0.5f))
        store.setFileTransferBanner("传输中 host_a.zip · 50%")

        // Connection error MUST reset hasFirstFrame and clear FileOffer / voice capsule / focus notice
        store.onConnectionError("QUIC timeout")
        assertFalse("onConnectionError must reset hasFirstFrame", store.current.hasFirstFrame)
        assertFalse(store.current.isConnected)
        assertFalse(store.current.isHandshaking)
        assertFalse(store.current.waitingForFrameRecovery)
        assertNull(store.current.pendingIncomingFileOffer)
        assertNull(store.current.voiceCapsuleText)
        assertFalse(store.current.isListeningVoice)
        assertNull(store.current.focusNotice)
        assertNull(store.current.fileTransferBanner)

        // Re-populate leaks then test disconnect
        store.onConnected("192.168.1.42:47890", "已连接")
        store.onFirstFrameRendered()
        store.onIncomingFileOffer(offerA)
        store.setVoiceCapsuleText("pending voice")
        store.setFocusNotice(FocusBorrowNotice("Mac HID active", 0.3f, 0.4f))
        store.onDisconnected()
        assertNull(store.current.pendingIncomingFileOffer)
        assertNull(store.current.voiceCapsuleText)
        assertNull(store.current.focusNotice)

        // Re-populate leaks on Host A, then project Host B snapshot -> zero leaks cross to Host B!
        store.onConnected("192.168.1.42:47890", "已连接")
        store.onIncomingFileOffer(offerA)
        store.setVoiceCapsuleText("dictation for Host A")
        store.setListeningVoice(true)
        store.setFocusNotice(FocusBorrowNotice("Mac HID active", 0.2f, 0.2f))
        store.setFileTransferBanner("正在发送 host_a.zip…")

        store.projectActiveHostSnapshot(
            hostId = "host-b",
            hostName = "Windows PC",
            hostOs = "windows",
            statusText = "已连接",
            lastError = "",
            connectedAddr = "192.168.1.50:47890",
            isConnected = true,
            hasFirstFrame = false,
            isReconnecting = false,
            reconnectExhausted = false,
            authRejected = false,
            hostAudioSupported = true,
            hostP2pEndpointId = "",
            hostFileTransferSupported = true,
            hostDisplays = emptyList(),
            activeDisplayId = "virtual",
            hostSupportsDisplaySwitch = true,
            hostVirtualDisplaySupported = true,
            activeAppBundleId = "",
            activeAppName = "",
            activeAppIsTerminal = false,
            negotiatedColorPrimaries = null,
            negotiatedColorTransfer = null,
            remoteAudioEnabled = true,
            rttMs = 12f
        )
        assertEquals("host-b", store.current.activeHostId)
        assertNull("Host A FileOffer must never leak into Host B", store.current.pendingIncomingFileOffer)
        assertNull("Host A voiceCapsuleText must never leak into Host B", store.current.voiceCapsuleText)
        assertFalse(store.current.isListeningVoice)
        assertNull("Host A focusNotice must never leak into Host B", store.current.focusNotice)
        assertNull("Host A fileTransferBanner must never leak into Host B", store.current.fileTransferBanner)
    }

    @Test
    fun lockOverlayVisibilityGateExposesReconnectAndQrReturnControlsOnOfflineOr401() {
        assertTrue(
            "Connected healthy session may show lock overlay",
            app.vela.android.ui.shouldDisplayConnectedLockOverlay(
                isConnected = true,
                authRejected = false,
                reconnectExhausted = false
            )
        )
        assertFalse(
            "Disconnected session must hide opaque lock overlay so reconnect controls stay visible",
            app.vela.android.ui.shouldDisplayConnectedLockOverlay(
                isConnected = false,
                authRejected = false,
                reconnectExhausted = false
            )
        )
        assertFalse(
            "401 auth rejection must hide opaque lock overlay so 返回扫码 stays visible",
            app.vela.android.ui.shouldDisplayConnectedLockOverlay(
                isConnected = false,
                authRejected = true,
                reconnectExhausted = true
            )
        )
        assertFalse(
            "Reconnect exhausted must hide opaque lock overlay",
            app.vela.android.ui.shouldDisplayConnectedLockOverlay(
                isConnected = true,
                authRejected = false,
                reconnectExhausted = true
            )
        )
    }

    @Test
    fun handshakingBeforeHelloAckKeepsIsConnectedFalseAndRejectsPrematureFirstFrame() {
        val store = SessionStateStore()

        // 1. Transport connected (pre-HelloAck): isHandshaking = true, isConnected = false
        store.onTransportConnected("192.168.1.42:47890", "正在握手认证…")
        assertTrue(store.current.isHandshaking)
        assertFalse(store.current.isConnected)
        assertFalse(store.current.hasFirstFrame)
        assertFalse(store.current.waitingForFrameRecovery)

        // Premature first-frame before HelloAck MUST be rejected
        assertFalse(store.onFirstFrameRendered())
        assertFalse(store.current.hasFirstFrame)

        // 2. Rejected before HelloAck: never flips isConnected to true
        store.onAuthRejected("配对令牌已失效")
        assertFalse(store.current.isConnected)
        assertFalse(store.current.isHandshaking)
        assertTrue(store.current.authRejected)

        // 3. Reconnect -> Transport connected -> HelloAck -> frame wait timeout -> explicit recovery (NOT fake first frame)
        store.onManualReconnectStarted()
        store.onTransportConnected("192.168.1.42:47890", "正在握手认证…")
        assertTrue(store.current.isHandshaking)
        assertFalse(store.current.isConnected)

        store.onConnected("192.168.1.42:47890", "已连接 · 局域网直连")
        assertTrue(store.current.isConnected)
        assertFalse(store.current.isHandshaking)
        assertFalse(store.current.hasFirstFrame)

        // Timeout enters explicit waitingForFrameRecovery WITHOUT falsely declaring hasFirstFrame = true
        store.onFrameWaitTimedOut()
        assertTrue(store.current.waitingForFrameRecovery)
        assertFalse(store.current.hasFirstFrame)

        // Real decoded output clears recovery and marks hasFirstFrame = true
        assertTrue(store.onFirstFrameRendered())
        assertTrue(store.current.hasFirstFrame)
        assertFalse(store.current.waitingForFrameRecovery)
    }

    @Test
    fun sameResolutionSwitchWaitsForRenderedOutputAfterTargetConfirmation() {
        val coord = SwitchTransitionCoordinator()
        val snap = coord.arm(
            "mac", 3, SwitchTransitionKind.DISPLAY_SWITCH, nowMs = 1L,
            outputAfterNs = 100L, awaitingDisplayId = "B", baselineWidth = 1920, baselineHeight = 1080
        )
        val a = longArrayOf(12, 5, 10, 1, 1920, 1080, 0, 90)
        assertEquals(90L, ndkRenderedGopStartNs(a, lastDecoded = 0L)) // Cold start.
        assertNull(ndkRenderedGopStartNs(a, lastDecoded = 12L))
        val submittedOnly = longArrayOf(12, 6, 11, 1, 1920, 1080, 0, 140)
        assertNull(ndkRenderedGopStartNs(submittedOnly, lastDecoded = 12L))

        // Additional outgoing frames may arrive after sending DisplayTargetControl.
        assertFalse(coord.onRenderedFrame("mac", 3, true, 110L, snap.token))
        assertFalse(coord.isWaitingForDisplayOutput(snap.token))
        assertFalse(coord.confirmDisplay("mac", 3, "A", nowNs = 115L))
        assertTrue(coord.confirmDisplay("mac", 3, "B", nowNs = 120L))
        assertFalse(coord.confirmDisplay("mac", 3, "B", nowNs = 130L))
        assertTrue(coord.isWaitingForDisplayOutput(snap.token))
        val delayedA = longArrayOf(13, 5, 11, 1, 1920, 1080, 0, 110)
        assertFalse(coord.onRenderedFrame("mac", 3, true, ndkRenderedGopStartNs(delayedA, 12L)!!, snap.token))
        assertTrue(coord.isBlockingInput)
        val freshB = longArrayOf(14, 5, 10, 1, 1920, 1080, 0, 130)
        assertTrue(coord.onRenderedFrame("mac", 3, true, ndkRenderedGopStartNs(freshB, 13L)!!, snap.token))
        assertFalse(coord.isWaitingForDisplayOutput(snap.token))
        assertFalse(coord.isBlockingInput)
    }

    @Test
    fun sameResolutionRetryRejectsAnEarlierOutputEvenWhenPollingRestarts() {
        val coord = SwitchTransitionCoordinator()
        val snap = coord.arm(
            "mac", 3, SwitchTransitionKind.DISPLAY_SWITCH, nowMs = 1L,
            outputAfterNs = 100L, baselineWidth = 1920, baselineHeight = 1080
        )
        val old = longArrayOf(12, 5, 10, 1, 1920, 1080, 0, 90)
        assertTrue(coord.onTimeout("mac", 3, snap.token))
        assertFalse(coord.isWaitingForDisplayOutput(snap.token))
        assertFalse(coord.onRenderedFrame("mac", 3, true, ndkRenderedGopStartNs(old, 0L)!!, snap.token))
        assertFalse(coord.onRenderedFrame("mac", 3, true, ndkRenderedGopStartNs(old.copyOf(7), 0L)!!, snap.token))
        assertTrue(coord.isTimedOut)
        assertTrue(coord.isBlockingInput)

        val retry = coord.onRetry(nowMs = 2L, nowNs = 150L)!!
        assertFalse(coord.isWaitingForDisplayOutput(snap.token))
        assertTrue(coord.isWaitingForDisplayOutput(retry.token))
        assertFalse(coord.onRenderedFrame("mac", 3, true, 160L, snap.token))
        assertFalse(coord.onRenderedFrame("mac", 3, true, 150L, retry.token))
        assertTrue(coord.isBlockingInput)
        // Identical size and GOP/frame IDs are valid when a new buffer actually reaches the Surface.
        val b = longArrayOf(14, 5, 10, 1, 1920, 1080, 0, 160)
        assertTrue(coord.onRenderedFrame("mac", 3, true, ndkRenderedGopStartNs(b, 13L)!!, retry.token))
        assertFalse(coord.isBlockingInput)
        assertNull(coord.activeSnapshot)
    }

    @Test
    fun switchTransitionTokenIsolationAndSameResolutionABASwitchSafety() {
        val coord = SwitchTransitionCoordinator()

        // 1. Switch #1 (A -> B): monotonic token #1 freezes input
        val sw1 = coord.arm(
            targetHostId = "host-b",
            targetConnectGeneration = 2,
            kind = SwitchTransitionKind.HOST_SWITCH,
            nowMs = 1_000L,
            outputAfterNs = 1_000L * 1_000_000,
            baselineWidth = 1920,
            baselineHeight = 1080
        )
        assertEquals(1L, sw1.token)
        assertTrue(coord.isBlockingInput)

        // Late frame from wrong host A, wrong generation, or un-acked B cannot clear Switch #1
        assertFalse(
            coord.onRenderedFrame(
                hostId = "host-a",
                connectGeneration = 1,
                helloAcked = true,
                gopStartNs = 1_050L * 1_000_000,
                callbackToken = sw1.token
            )
        )
        assertFalse(
            coord.onRenderedFrame(
                hostId = "host-b",
                connectGeneration = 1, // stale generation
                helloAcked = true,
                gopStartNs = 1_060L * 1_000_000,
                callbackToken = sw1.token
            )
        )
        assertFalse(
            coord.onRenderedFrame(
                hostId = "host-b",
                connectGeneration = 2,
                helloAcked = false, // pre-HelloAck!
                gopStartNs = 1_070L * 1_000_000,
                callbackToken = sw1.token
            )
        )
        assertTrue(coord.isBlockingInput)

        // 2. Switch #2 (B -> A) armed BEFORE Switch #1's late callback / timeout fires!
        val sw2 = coord.arm(
            targetHostId = "host-a",
            targetConnectGeneration = 1,
            kind = SwitchTransitionKind.HOST_SWITCH,
            nowMs = 1_100L,
            outputAfterNs = 1_100L * 1_000_000,
            baselineWidth = 1920,
            baselineHeight = 1080
        )
        assertEquals(2L, sw2.token)

        // Late callback from Switch #1 (token 1) targeting host-b OR stale token 1 targeting host-a MUST NOT clear Switch #2!
        assertFalse(
            coord.onRenderedFrame(
                hostId = "host-b",
                connectGeneration = 2,
                helloAcked = true,
                gopStartNs = 1_110L * 1_000_000,
                callbackToken = sw1.token
            )
        )
        assertFalse(
            coord.onRenderedFrame(
                hostId = "host-a",
                connectGeneration = 1,
                helloAcked = true,
                gopStartNs = 1_115L * 1_000_000,
                callbackToken = sw1.token // stale callback from before Switch #2!
            )
        )
        // Late timeout from Switch #1 cannot time out Switch #2
        assertFalse(coord.onTimeout("host-b", 2, sw1.token))
        assertFalse(coord.isTimedOut)
        assertTrue(coord.isBlockingInput)

        // 3. Same resolution (1920x1080) on A->B->A:
        //    Fresh rendered output matching (host-a, gen=1, token=2, helloAcked=true) cleanly clears Switch #2!
        assertTrue(
            coord.onRenderedFrame(
                hostId = "host-a",
                connectGeneration = 1,
                helloAcked = true,
                gopStartNs = 1_130L * 1_000_000,
                callbackToken = sw2.token
            )
        )
        assertFalse(coord.isBlockingInput)
        assertNull(coord.activeSnapshot)

        // 4. Timeout on Switch #3 enters explicit timedOut recovery state & KEEPS input frozen!
        val sw3 = coord.arm(
            targetHostId = "host-b",
            targetConnectGeneration = 3,
            kind = SwitchTransitionKind.HOST_SWITCH,
            nowMs = 2_000L,
            outputAfterNs = 2_000L * 1_000_000
        )
        assertTrue(coord.onTimeout("host-b", 3, sw3.token))
        assertTrue(coord.isTimedOut)
        assertTrue("Timeout must NEVER auto-clear to operable; remote input stays frozen", coord.isBlockingInput)

        // User retry mints a fresh token while keeping input frozen until real rendered output lands
        val retried = coord.onRetry(nowMs = 5_100L, nowNs = 5_100_000_000L)
        assertNotNull(retried)
        assertTrue(retried!!.token > sw3.token)
        assertFalse(coord.isTimedOut)
        assertTrue(coord.isBlockingInput)

        assertTrue(
            coord.onRenderedFrame(
                hostId = "host-b",
                connectGeneration = 3,
                helloAcked = true,
                gopStartNs = 5_200L * 1_000_000,
                callbackToken = retried.token
            )
        )
        assertFalse(coord.isBlockingInput)
    }

    @Test
    fun orientationModeSupportsManualPortraitOverrideAndTrueLockReturnToAuto() {
        val store = SessionStateStore()
        store.initialize(
            hostId = "mac-1",
            hostName = "MacBook Pro",
            hostOs = "macos",
            directTouchMode = false,
            remoteAudioEnabled = true,
            preferredRefreshHz = 120,
            displayPlacement = "right",
            clientCursorEnabled = true,
            videoColorMode = "auto",
            swapCtrlAndCmd = false,
            telemetryHudEnabled = false,
            isPortrait = false
        )
        assertEquals(SessionOrientationMode.AUTO, store.current.orientationMode)
        assertFalse(store.current.orientationLocked)

        // 1. From landscape tablet -> tap "转竖屏": forces portrait WITHOUT blocking host sync!
        val forcedPortrait = store.rotateToOppositeOrientation()
        assertEquals(SessionOrientationMode.FORCE_PORTRAIT, forcedPortrait)
        assertEquals(SessionOrientationMode.FORCE_PORTRAIT, store.current.orientationMode)
        assertFalse("Manual portrait switch must allow host SetOrientation sync", store.current.orientationLocked)

        // Container actually rotates to portrait -> tapping rotate again flips to FORCE_LANDSCAPE
        store.setPortrait(true)
        val forcedLandscape = store.rotateToOppositeOrientation()
        assertEquals(SessionOrientationMode.FORCE_LANDSCAPE, forcedLandscape)
        assertFalse(store.current.orientationLocked)

        // 2. Tapping lock tile while in manual override ("跟随系统") returns cleanly to AUTO
        assertFalse(store.toggleOrientationLocked())
        assertEquals(SessionOrientationMode.AUTO, store.current.orientationMode)
        assertFalse(store.current.orientationLocked)

        // 3. Tapping lock tile while in AUTO locks BOTH Android & host sync
        assertTrue(store.toggleOrientationLocked())
        assertEquals(SessionOrientationMode.LOCKED, store.current.orientationMode)
        assertTrue(store.current.orientationLocked)

        // 4. Tapping rotate while locked breaks lock so deliberate portrait/landscape switch still works
        store.setPortrait(false)
        assertEquals(SessionOrientationMode.FORCE_PORTRAIT, store.rotateToOppositeOrientation())
        assertFalse(store.current.orientationLocked)
    }

    @Test
    fun pendingDisplaySwitchTrackerConfirmsSuccessDetectsVirtualFallbackAndHandlesTimeout() {
        val tracker = PendingDisplaySwitchTracker(timeoutMs = 8_000L)
        val displays = listOf(
            HostDisplayOption("virtual", "虚拟副屏", 2560, 1440, 2, isPrimary = false, isVirtual = true),
            HostDisplayOption("primary", "DISPLAY1", 3840, 2160, 2, isPrimary = true, isVirtual = false),
            HostDisplayOption("physical:2", "DISPLAY2", 2560, 1440, 1, isPrimary = false, isVirtual = false)
        )

        // 1. User requests "virtual" on win-1; Windows fails VDD attach and falls back to "primary"
        tracker.arm("win-1", "virtual", "虚拟副屏", nowMs = 1_000L, switchToken = 7L)
        // Update from unrelated standby host must NOT consume or clear win-1's pending switch
        assertNull(tracker.onHostDisplaysUpdate("mac-1", "virtual", displays, nowMs = 1_100L))
        assertNotNull(tracker.current)

        val fallback = tracker.onHostDisplaysUpdate("win-1", "primary", displays, nowMs = 1_400L)
        assertTrue(fallback is DisplaySwitchConfirmation.Fallback)
        val fb = fallback as DisplaySwitchConfirmation.Fallback
        assertTrue(fb.isVirtualDisplayFailure)
        assertEquals("primary", fb.activeDisplayId)
        assertEquals("DISPLAY1", fb.resolvedLabel)
        assertEquals(7L, fb.switchToken)
        assertNull("Pending switch must clear after fallback confirmation", tracker.current)

        // 2. User requests "virtual" on mac-1; macOS succeeds and reports activeDisplayId = "virtual"
        tracker.arm("mac-1", "virtual", "虚拟副屏", nowMs = 2_000L, switchToken = 8L)
        val confirmed = tracker.onHostDisplaysUpdate("mac-1", "virtual", displays, nowMs = 2_300L)
        assertTrue(confirmed is DisplaySwitchConfirmation.Confirmed)
        val ok = confirmed as DisplaySwitchConfirmation.Confirmed
        assertEquals("virtual", ok.activeDisplayId)
        assertEquals("虚拟副屏", ok.resolvedLabel)
        assertNull(tracker.current)

        // 3. Stale update past timeout window expires silently
        tracker.arm("win-1", "physical:2", "DISPLAY2", nowMs = 3_000L, switchToken = 9L)
        assertNull(tracker.onHostDisplaysUpdate("win-1", "primary", displays, nowMs = 11_500L))
        assertNull(tracker.current)

        // 4. Explicit clear on disconnect/host-switch removes pending entry
        tracker.arm("win-1", "virtual", "虚拟副屏", nowMs = 12_000L, switchToken = 10L)
        tracker.clear("mac-1")
        assertNotNull(tracker.current)
        tracker.clear("win-1")
        assertNull(tracker.current)
    }

    @Test
    fun orientationChangeVerifierConfirmsRealRotationAndRollsBackOsBlockedRotation() {
        val store = SessionStateStore()
        store.initialize(
            hostId = "win-1",
            hostName = "ZYX-HOME",
            hostOs = "windows",
            directTouchMode = false,
            remoteAudioEnabled = true,
            preferredRefreshHz = 120,
            displayPlacement = "right",
            clientCursorEnabled = true,
            videoColorMode = "auto",
            swapCtrlAndCmd = false,
            telemetryHudEnabled = false,
            isPortrait = false
        )
        val verifier = OrientationChangeVerifier()

        // 1. Successful rotation: landscape -> FORCE_PORTRAIT -> onConfigurationChanged(true) confirms
        assertEquals(SessionOrientationMode.FORCE_PORTRAIT, store.rotateToOppositeOrientation())
        val token1 = verifier.begin(expectPortrait = true)
        assertTrue(verifier.hasPending)

        // Intermediate config event still reporting landscape does NOT prematurely resolve
        val interim = verifier.onConfigurationChanged(actualPortrait = false)
        assertEquals(OrientationVerifyOutcomeKind.NONE, interim.kind)
        assertTrue(verifier.hasPending)

        // Real portrait configuration arrives -> CONFIRMED!
        val confirmed = verifier.onConfigurationChanged(actualPortrait = true)
        assertEquals(OrientationVerifyOutcomeKind.CONFIRMED, confirmed.kind)
        assertTrue(confirmed.expectedPortrait)
        assertFalse(verifier.hasPending)
        store.setPortrait(true)

        // Late timeout callback for token1 is safely ignored
        assertEquals(
            OrientationVerifyOutcomeKind.NONE,
            verifier.onVerifyTimeout(token1, actualPortrait = false).kind
        )

        // 2. OS/keyboard-blocked rotation: portrait -> FORCE_LANDSCAPE -> 400ms later still portrait -> BLOCKED_ROLLBACK!
        assertEquals(SessionOrientationMode.FORCE_LANDSCAPE, store.rotateToOppositeOrientation())
        val token2 = verifier.begin(expectPortrait = false)
        val blocked = verifier.onVerifyTimeout(token2, actualPortrait = true)
        assertEquals(OrientationVerifyOutcomeKind.BLOCKED_ROLLBACK, blocked.kind)
        assertFalse(blocked.expectedPortrait)
        assertTrue(blocked.actualPortrait)
        assertFalse(verifier.hasPending)

        store.rollbackBlockedOrientation(actualPortrait = blocked.actualPortrait)
        assertEquals(SessionOrientationMode.AUTO, store.current.orientationMode)
        assertFalse(store.current.orientationLocked)
        assertTrue(store.current.isPortrait)

        // 3. Cancel invalidates active token (e.g. user tapped orientation lock before 400ms elapsed)
        val token3 = verifier.begin(expectPortrait = false)
        verifier.cancel()
        assertFalse(verifier.hasPending)
        assertEquals(
            OrientationVerifyOutcomeKind.NONE,
            verifier.onVerifyTimeout(token3, actualPortrait = true).kind
        )
    }

    @Test
    fun pongAndRemoteInputTimestampsTrackAndResetAcrossLifecycleAndHostSwitch() {
        val store = SessionStateStore()
        store.onConnected("192.168.1.42:47890", "已连接")
        assertEquals(0L, store.current.lastPongAtMs)
        assertEquals(0L, store.current.lastRemoteInputAtMs)

        val pong = SessionControlParser.parsePong(
            JSONObject()
                .put("ts_us", 1_000_000L)
                .put("rtt_us", 0L)
                .put("fps", 60)
                .put("bitrate_kbps", 8_000)
        )
        store.onPongReceived(pong, nowUs = 1_004_500L, receivedAtMs = 50_000L)
        assertEquals(50_000L, store.current.lastPongAtMs)
        assertEquals(4.5f, store.current.telemetry.rttMs, 0.01f)

        store.onRemoteInputSent(51_200L)
        assertEquals(51_200L, store.current.lastRemoteInputAtMs)
        // Non-monotonic older timestamp does not overwrite newer timestamp
        store.onRemoteInputSent(50_100L)
        assertEquals(51_200L, store.current.lastRemoteInputAtMs)

        // Host switch projects incoming slot's lastPongAtMs and resets remote input timestamp
        store.projectActiveHostSnapshot(
            hostId = "host-b",
            hostName = "Windows PC",
            hostOs = "windows",
            statusText = "已连接",
            lastError = "",
            connectedAddr = "192.168.1.50:47890",
            isConnected = true,
            hasFirstFrame = true,
            isReconnecting = false,
            reconnectExhausted = false,
            authRejected = false,
            hostAudioSupported = true,
            hostP2pEndpointId = "",
            hostFileTransferSupported = true,
            hostDisplays = emptyList(),
            activeDisplayId = "primary",
            hostSupportsDisplaySwitch = true,
            hostVirtualDisplaySupported = true,
            activeAppBundleId = "",
            activeAppName = "",
            activeAppIsTerminal = false,
            negotiatedColorPrimaries = null,
            negotiatedColorTransfer = null,
            remoteAudioEnabled = true,
            rttMs = 6.2f,
            lastPongAtMs = 49_800L
        )
        assertEquals(49_800L, store.current.lastPongAtMs)
        assertEquals(0L, store.current.lastRemoteInputAtMs)

        store.onDisconnected()
        assertEquals(0L, store.current.lastPongAtMs)
        assertEquals(0L, store.current.lastRemoteInputAtMs)
    }

    @Test
    fun v07TouchpadConfigAutoImeLockGestureSheetRomConflictAndKeepaliveHealthTransitions() {
        val store = SessionStateStore()
        val initialConfig = TouchpadTuningConfig(
            preset = GesturePreset.CHORDED_MODIFIER,
            pointerSpeed = 1.4f,
            scrollSpeed = 0.8f,
            chordedSecondaryRole = ChordedSecondaryRole.PRECISION_DRAG
        )
        val initialKeepalive = KeepaliveHealthStatus(
            notificationsGranted = false,
            ignoringBatteryOptimizations = false,
            fgsRunning = false
        )

        store.initialize(
            hostName = "Mac Studio",
            hostOs = "macos",
            directTouchMode = false,
            remoteAudioEnabled = true,
            preferredRefreshHz = 0,
            displayPlacement = "right",
            clientCursorEnabled = true,
            videoColorMode = "auto",
            swapCtrlAndCmd = false,
            telemetryHudEnabled = false,
            isPortrait = true,
            touchpadConfig = initialConfig,
            autoImeLocked = true,
            keepaliveHealth = initialKeepalive
        )

        assertEquals(initialConfig, store.current.touchpadConfig)
        assertTrue(store.current.autoImeLocked)
        assertFalse(store.current.showGestureSettingsSheet)
        assertFalse(store.current.threeFingerRomConflictDetected)
        assertEquals(initialKeepalive, store.current.keepaliveHealth)

        // setTouchpadConfig sanitizes speeds
        store.setTouchpadConfig(initialConfig.copy(pointerSpeed = 4.5f, scrollSpeed = 0.1f))
        assertEquals(TouchpadTuningConfig.MAX_SPEED, store.current.touchpadConfig.pointerSpeed, 0.001f)
        assertEquals(TouchpadTuningConfig.MIN_SPEED, store.current.touchpadConfig.scrollSpeed, 0.001f)

        // Auto-IME lock, gesture sheet, ROM conflict, and keepalive health mutators
        store.setAutoImeLocked(false)
        assertFalse(store.current.autoImeLocked)
        store.setShowGestureSettingsSheet(true)
        assertTrue(store.current.showGestureSettingsSheet)
        store.setThreeFingerRomConflictDetected(true)
        assertTrue(store.current.threeFingerRomConflictDetected)

        val healthyKeepalive = KeepaliveHealthStatus(
            notificationsGranted = true,
            ignoringBatteryOptimizations = true,
            fgsRunning = true
        )
        store.setKeepaliveHealth(healthyKeepalive)
        assertTrue(store.current.keepaliveHealth.isOptimal)
        assertEquals(healthyKeepalive, store.current.keepaliveHealth)

        // Disconnect preserves user preferences (touchpadConfig, autoImeLocked, keepaliveHealth)
        store.onDisconnected()
        assertEquals(GesturePreset.CHORDED_MODIFIER, store.current.touchpadConfig.preset)
        assertFalse(store.current.autoImeLocked)
        assertEquals(healthyKeepalive, store.current.keepaliveHealth)
    }

    @Test
    fun gamepadControlParsersAndSessionStoreStateLifecycleStayConsistent() {
        // Parse canonical & legacy GamepadStatus
        val canonicalStatus = SessionControlParser.parseGamepadStatus(
            JSONObject()
                .put("slot", 1)
                .put("connected", true)
                .put("driver_ready", true)
                .put("kind", "dual_shock4")
                .put("message", "ViGEmBus ready")
        )
        assertEquals(1, canonicalStatus.slot)
        assertTrue(canonicalStatus.connected)
        assertTrue(canonicalStatus.driverReady)
        assertEquals(GamepadTargetKind.DUALSHOCK_4, canonicalStatus.kind)
        assertEquals("ViGEmBus ready", canonicalStatus.message)

        val legacyStatus = SessionControlParser.parseGamepadStatus(
            JSONObject().put("slot", 0).put("connected", false)
        )
        assertEquals(0, legacyStatus.slot)
        assertFalse(legacyStatus.connected)
        assertFalse(legacyStatus.driverReady)
        assertEquals(GamepadTargetKind.XBOX_360, legacyStatus.kind)
        assertEquals("", legacyStatus.message)

        // Parse canonical & legacy GamepadRumble with out-of-range clamping
        val rumble = SessionControlParser.parseGamepadRumble(
            JSONObject()
                .put("slot", 5)
                .put("large_motor", 300)
                .put("small_motor", -10)
                .put("duration_ms", 250)
        )
        assertEquals(3, rumble.slot)
        assertEquals(255, rumble.largeMotor)
        assertEquals(0, rumble.smallMotor)
        assertEquals(250, rumble.durationMs)

        val legacyRumble = SessionControlParser.parseGamepadRumble(
            JSONObject()
                .put("slot", 0)
                .put("large_motor", 180)
                .put("small_motor", 64)
        )
        assertEquals(0, legacyRumble.durationMs)

        // Store state & cross-host driver status isolation
        val store = SessionStateStore()
        store.onConnected("192.168.1.50:47890", "已连接")
        store.onGamepadStatusReceived(canonicalStatus)
        assertEquals(true, store.current.gamepadDriverReady)
        assertEquals("ViGEmBus ready", store.current.gamepadStatusMessage)

        val ps5 = GamepadDeviceDescriptor.from(
            deviceId = 7,
            name = "DualSense Wireless Controller",
            vendorId = GamepadDeviceDescriptor.VENDOR_SONY,
            productId = GamepadDeviceDescriptor.PID_DUALSENSE,
            hasVibrator = true
        )
        store.setConnectedHardwareGamepads(listOf(ConnectedGamepadUiItem(slot = 0, descriptor = ps5)))
        assertEquals(1, store.current.connectedHardwareGamepads.size)
        assertEquals(GamepadHardwareProfile.PLAYSTATION_DUALSENSE, store.current.connectedHardwareGamepads[0].profile)

        // Virtual gamepad edit mode forces visibility, hiding clears edit mode & slot
        store.setVirtualGamepadVisible(true, assignedSlot = 1)
        assertTrue(store.current.virtualGamepadVisible)
        assertEquals(1, store.current.virtualGamepadSlot)
        store.setVirtualGamepadEditMode(true)
        assertTrue(store.current.virtualGamepadEditMode)
        store.setVirtualGamepadVisible(false)
        assertFalse(store.current.virtualGamepadVisible)
        assertFalse(store.current.virtualGamepadEditMode)
        assertNull(store.current.virtualGamepadSlot)

        // Settings clamping
        store.setGamepadEmulationMode(GamepadEmulationMode.DUALSHOCK_4)
        store.setGamepadStickDeadzone(0.5f)
        store.setGamepadRumbleIntensity(1.5f)
        store.setGamepadSwapNintendoButtons(false)
        store.setGamepadRumbleEnabled(false)
        store.setGamepadPhoneRumbleFallback(false)
        store.setVirtualGamepadConfig(VirtualGamepadConfig(glyphStyle = VirtualGamepadGlyphStyle.PLAYSTATION))
        assertEquals(GamepadEmulationMode.DUALSHOCK_4, store.current.gamepadEmulationMode)
        assertEquals(HardwareGamepadConfig.MAX_STICK_DEADZONE, store.current.gamepadStickDeadzone, 0.0001f)
        assertEquals(1.0f, store.current.gamepadRumbleIntensity, 0.0001f)
        assertFalse(store.current.gamepadSwapNintendoButtons)
        assertFalse(store.current.gamepadRumbleEnabled)
        assertFalse(store.current.gamepadPhoneRumbleFallback)
        assertEquals(VirtualGamepadGlyphStyle.PLAYSTATION, store.current.virtualGamepadConfig.glyphStyle)

        // Switching hosts resets host-specific gamepad driver readiness (no stale Windows status on macOS)
        store.projectActiveHostSnapshot(
            hostId = "mac-1",
            hostName = "MacBook Pro",
            hostOs = "macos",
            statusText = "已连接",
            lastError = "",
            connectedAddr = "192.168.1.42:47890",
            isConnected = true,
            hasFirstFrame = true,
            isReconnecting = false,
            reconnectExhausted = false,
            authRejected = false,
            hostAudioSupported = true,
            hostP2pEndpointId = "",
            hostFileTransferSupported = true,
            hostDisplays = emptyList(),
            activeDisplayId = "virtual",
            hostSupportsDisplaySwitch = true,
            hostVirtualDisplaySupported = true,
            activeAppBundleId = "",
            activeAppName = "",
            activeAppIsTerminal = false,
            negotiatedColorPrimaries = null,
            negotiatedColorTransfer = null,
            remoteAudioEnabled = true,
            rttMs = 3.0f
        )
        assertNull(store.current.gamepadDriverReady)
        assertNull(store.current.gamepadStatusMessage)
    }

    @Test
    fun highFrequencyTelemetryUpdatesEmitOnlyOnTelemetryStateAndNotStructuralUiState() {
        val store = SessionStateStore()
        store.onConnected("192.168.1.50:47890", "已连接 · 局域网")

        val structuralBefore = store.state.value
        assertEquals(0, store.telemetryState.value.liveFps)
        assertEquals(0f, store.telemetryState.value.rttMs, 0.001f)

        // 4-6Hz FPS, 250ms live QUIC RTT, Pong, loss%, and remote-input timestamps must NEVER
        // mutate `store.state` (preserving reference identity -> ZERO Compose recompositions when HUD hidden).
        store.onVideoStatsUpdated(fps = 120, stillActive = false)
        store.onTransportRttSample(rttMs = 3.5f, sampleAtMs = 1_000L)
        store.onPongReceived(
            sample = PongTelemetrySample(tsUs = 100_000L, hostRttUs = 4_000L, hostFps = 120, bitrateKbps = 24_000),
            nowUs = 104_500L,
            receivedAtMs = 1_250L
        )
        store.onLossPctUpdated(lossPct = 1.25f)
        store.onRemoteInputSent(nowMs = 1_300L)

        assertTrue(
            "High-frequency telemetry ticks must NOT emit onto structural store.state",
            store.state.value === structuralBefore
        )

        val leaf = store.telemetryState.value
        assertEquals(120, leaf.liveFps)
        assertEquals(120, leaf.hostFps)
        assertTrue(leaf.hasReceivedFpsSample)
        assertEquals(4.5f, leaf.rttMs, 0.01f)
        assertEquals(24_000, leaf.bitrateKbps)
        assertEquals(1.25f, leaf.lossPct, 0.001f)
        assertEquals(1_250L, leaf.lastPongAtMs)
        assertEquals(1_300L, leaf.lastRemoteInputAtMs)
        assertEquals(2, leaf.sampleCount)

        // Merged `store.current` and `withTelemetry` remain 100% consistent for imperative callers & leaf UI.
        val merged = store.current
        assertEquals(120, merged.liveFps)
        assertEquals(4.5f, merged.telemetry.rttMs, 0.01f)
        assertEquals(1.25f, merged.telemetry.lossPct, 0.001f)
        assertEquals(24_000, merged.telemetry.bitrateKbps)
        assertEquals(1_250L, merged.lastPongAtMs)
        assertEquals(1_300L, merged.lastRemoteInputAtMs)
    }
}
