package app.vela.android.clipboard

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream

class VelaClipboardBridgeTest {

    @Test
    fun sha256HexMatchesKnownVector() {
        assertEquals(
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
            VelaClipboardCodec.sha256Hex("hello")
        )
    }

    @Test
    fun dedupPreventsRemoteToLocalPingPongLoop() {
        val tracker = ClipboardDedupTracker()
        val remoteHash = VelaClipboardCodec.sha256Hex("copied on macOS")

        assertTrue("First remote push should apply", tracker.shouldApplyRemote(remoteHash))
        assertFalse("Duplicate remote push must be skipped", tracker.shouldApplyRemote(remoteHash))
        assertFalse(
            "Local listener echo after applying remote clip must NOT push back",
            tracker.shouldPushLocal(remoteHash)
        )

        val localHash = VelaClipboardCodec.sha256Hex("copied on Android")
        assertTrue("Distinct local copy should push", tracker.shouldPushLocal(localHash))
        assertFalse("Duplicate local copy should not re-push", tracker.shouldPushLocal(localHash))
        assertFalse(
            "Echoed remote copy of what we just pushed must NOT re-apply",
            tracker.shouldApplyRemote(localHash)
        )

        tracker.reset()
        assertTrue("After reset, same hash may apply again", tracker.shouldApplyRemote(remoteHash))
    }

    @Test
    fun enforcesOnePointTwoMiBImageCap() {
        assertEquals(1_258_291, VelaClipboardCodec.MAX_IMAGE_BYTES)
        assertFalse(VelaClipboardCodec.isWithinImageLimit(0))
        assertFalse(VelaClipboardCodec.isWithinImageLimit(-1))
        assertTrue(VelaClipboardCodec.isWithinImageLimit(1))
        assertTrue(VelaClipboardCodec.isWithinImageLimit(VelaClipboardCodec.MAX_IMAGE_BYTES))
        assertFalse(VelaClipboardCodec.isWithinImageLimit(VelaClipboardCodec.MAX_IMAGE_BYTES + 1))
    }

    @Test
    fun readBoundedBytesAbortsBeforeUnboundedAllocationOnOversizedStream() {
        val exact = ByteArray(1024) { (it and 0x7F).toByte() }
        val readExact = VelaClipboardCodec.readBoundedBytes(ByteArrayInputStream(exact), maxBytes = 1024)
        assertNotNull(readExact)
        assertArrayEquals(exact, readExact)

        val oversized = ByteArray(1025) { 0x42 }
        assertNull(VelaClipboardCodec.readBoundedBytes(ByteArrayInputStream(oversized), maxBytes = 1024))
    }
}
