package app.vela.android.session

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
            sessionAutoAcceptFiles = false,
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
}
