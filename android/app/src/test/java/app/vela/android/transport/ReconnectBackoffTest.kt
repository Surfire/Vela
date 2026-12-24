package app.vela.android.transport

import app.vela.android.session.SessionDisconnectClassifier
import app.vela.android.session.SessionStateStore
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ReconnectBackoffTest {

    @Test
    fun returnsDefaultExponentialDelaySequenceAndExhaustsToNull() {
        val backoff = ReconnectBackoff()
        assertEquals(5, backoff.maxAttempts)
        assertEquals(0, backoff.attemptCount)
        assertFalse(backoff.isCancelled)

        val expected = listOf(1000L, 2000L, 4000L, 8000L, 12000L)
        val actual = mutableListOf<Long>()
        for (i in expected.indices) {
            val delay = backoff.nextDelayMs()
            assertEquals(expected[i], delay)
            assertEquals(i + 1, backoff.attemptCount)
            actual.add(delay!!)
        }
        assertEquals(expected, actual)

        // Exhausted: subsequent calls return null without advancing attemptCount
        assertNull(backoff.nextDelayMs())
        assertNull(backoff.nextDelayMs())
        assertEquals(5, backoff.attemptCount)
    }

    @Test
    fun resetRestoresFullSequenceFromBeginning() {
        val backoff = ReconnectBackoff()
        assertEquals(1000L, backoff.nextDelayMs())
        assertEquals(2000L, backoff.nextDelayMs())
        assertEquals(2, backoff.attemptCount)

        backoff.cancel()
        assertTrue(backoff.isCancelled)
        assertNull(backoff.nextDelayMs())

        backoff.reset()
        assertFalse(backoff.isCancelled)
        assertEquals(0, backoff.attemptCount)
        assertEquals(1000L, backoff.nextDelayMs())
        assertEquals(1, backoff.attemptCount)
    }

    @Test
    fun cancelStopsRetriesImmediately() {
        val backoff = ReconnectBackoff(delaysMs = listOf(500L, 1000L, 2000L))
        assertEquals(3, backoff.maxAttempts)
        assertEquals(500L, backoff.nextDelayMs())
        assertEquals(1, backoff.attemptCount)

        backoff.cancel()
        assertTrue(backoff.isCancelled)
        assertNull(backoff.nextDelayMs())
        assertEquals(1, backoff.attemptCount)
    }

    @Test
    fun jitterAppliesSymmetricBoundsAndNetworkRecoveryResetsExhaustion() {
        val lowJitter = ReconnectBackoff(
            delaysMs = listOf(1000L, 2000L),
            jitterFraction = 0.2,
            randomUnit = { 0.0 }
        )
        assertEquals(800L, lowJitter.nextDelayMs())
        assertEquals(1600L, lowJitter.nextDelayMs())
        assertNull(lowJitter.nextDelayMs())

        // Network change re-arms exhausted backoff!
        assertTrue(lowJitter.onNetworkAvailable())
        assertEquals(0, lowJitter.attemptCount)
        assertEquals(800L, lowJitter.nextDelayMs())

        // Cancelled backoff must NOT re-arm on network change
        lowJitter.cancel()
        assertFalse(lowJitter.onNetworkAvailable())
        assertNull(lowJitter.nextDelayMs())

        val highJitter = ReconnectBackoff(
            delaysMs = listOf(1000L),
            jitterFraction = 0.2,
            randomUnit = { 1.0 }
        )
        assertEquals(1200L, highJitter.nextDelayMs())
    }

    @Test
    fun endpointPortIsNotAnAuthCode() {
        val timeout = "all candidate endpoints failed: 127.0.0.1:54010: TLS error: QUIC handshake timed out"
        assertEquals(SessionDisconnectClassifier.DisconnectReasonKind.STANDARD, SessionDisconnectClassifier.classify(timeout))
        for (reason in listOf("error 401", "401 unauthorized", "closed by peer: revoked (code 401)")) {
            assertEquals(reason, SessionDisconnectClassifier.DisconnectReasonKind.AUTH_REJECTED, SessionDisconnectClassifier.classify(reason))
        }
    }

    @Test
    fun sessionHandoffDisconnectClassifierAndFastBackoffSchedule() {
        assertEquals(
            SessionDisconnectClassifier.DisconnectReasonKind.SESSION_HANDOFF,
            SessionDisconnectClassifier.classify("connection closed: session handoff")
        )
        assertEquals(
            SessionDisconnectClassifier.DisconnectReasonKind.SESSION_HANDOFF,
            SessionDisconnectClassifier.classify("ApplicationClose: server shutdown (code 0)")
        )
        assertEquals(
            SessionDisconnectClassifier.DisconnectReasonKind.SESSION_HANDOFF,
            SessionDisconnectClassifier.classify("control closed: server shutdown")
        )
        assertEquals(
            SessionDisconnectClassifier.DisconnectReasonKind.AUTH_REJECTED,
            SessionDisconnectClassifier.classify("401 unauthorized")
        )
        assertEquals(
            SessionDisconnectClassifier.DisconnectReasonKind.STANDARD,
            SessionDisconnectClassifier.classify("connection timed out")
        )

        assertTrue(SessionDisconnectClassifier.isSessionHandoff("control closed: closed by peer: session handoff (code 0)"))
        for (reason in listOf(
            "control closed: closed by peer: session handoff (code 503)",
            "control closed: QUIC read error: connection lost (closed by peer: session handoff failed (code 0))",
            "server shutdown cancelled"
        )) {
            assertFalse(reason, SessionDisconnectClassifier.isSessionHandoff(reason))
        }

        val backoff = ReconnectBackoff()
        backoff.resetForMode(ReconnectBackoff.ReconnectMode.SESSION_HANDOFF)
        assertEquals(ReconnectBackoff.ReconnectMode.SESSION_HANDOFF, backoff.mode)
        assertEquals(6, backoff.maxAttempts)

        val expectedHandoff = listOf(200L, 450L, 900L, 1800L, 3500L, 6000L)
        val actualHandoff = mutableListOf<Long>()
        repeat(expectedHandoff.size) {
            actualHandoff.add(backoff.nextDelayMs()!!)
        }
        assertEquals(expectedHandoff, actualHandoff)
        assertNull(backoff.nextDelayMs())

        // Reset restores standard exponential schedule
        backoff.reset()
        assertEquals(ReconnectBackoff.ReconnectMode.STANDARD, backoff.mode)
        assertEquals(5, backoff.maxAttempts)
        assertEquals(1000L, backoff.nextDelayMs())
    }

    @Test
    fun sessionStateStorePreservesLastRenderedFrameAcrossSessionHandoffReconnect() {
        val store = SessionStateStore()
        store.onHostCapabilities(
            hostOs = "windows",
            audioSupported = true,
            p2pEndpointId = "",
            fileTransferSupported = true
        )
        store.onConnected("192.168.1.10:47890", "已连接 · 局域网")
        assertTrue(store.onFirstFrameRendered())
        assertTrue(store.current.hasFirstFrame)

        // Session handoff disconnect MUST retain hasFirstFrame=true (zero black flash!)
        store.onDisconnected(preserveFrameForHandoff = true)
        assertFalse(store.current.isConnected)
        assertTrue(store.current.hasFirstFrame)
        assertTrue(store.current.isSessionHandoffReconnecting)
        assertEquals("正在切换 Windows 桌面会话…", store.current.statusText)

        store.onAutoReconnectScheduled(attempt = 1, maxAttempts = 6, isSessionHandoff = true)
        assertTrue(store.current.hasFirstFrame)
        assertTrue(store.current.isSessionHandoffReconnecting)
        assertEquals("正在切换 Windows 桌面会话…", store.current.statusText)

        store.onTransportConnected("192.168.1.10:47890", preserveFrameForHandoff = true)
        assertTrue(store.current.hasFirstFrame)
        assertTrue(store.current.isSessionHandoffReconnecting)

        store.onConnected("192.168.1.10:47890", "已自动重连 · 局域网")
        assertTrue(store.onFirstFrameRendered())
        assertFalse(store.current.isSessionHandoffReconnecting)
        assertTrue(store.current.hasFirstFrame)
    }
}
