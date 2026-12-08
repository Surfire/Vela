package app.vela.android.transport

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
}
