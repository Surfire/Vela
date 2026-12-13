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

    @Test
    fun dedupTracker32EntryRingResistsEvictionAcrossMixedUpdates() {
        val tracker = ClipboardDedupTracker()
        val hashes = (1..32).map { i -> VelaClipboardCodec.sha256Hex("clip-item-$i") }

        // Record 32 distinct hashes: all 32 remain suppressed against echo loops
        for (h in hashes) {
            assertTrue(tracker.shouldApplyRemote(h))
        }
        assertEquals(32, tracker.size())
        for (h in hashes) {
            assertFalse("All 32 recent hashes must resist eviction", tracker.shouldPushLocal(h))
        }

        // 33rd hash evicts only the oldest (hashes[0]) while retaining hashes[1..31]
        val hash33 = VelaClipboardCodec.sha256Hex("clip-item-33")
        assertTrue(tracker.shouldApplyRemote(hash33))
        assertEquals(32, tracker.size())
        assertFalse("Second-oldest hash must still be present", tracker.shouldPushLocal(hashes[1]))
        assertTrue("Oldest hash evicted after 33rd entry may push again", tracker.shouldPushLocal(hashes[0]))
    }

    @Test
    fun webpRemoteImageEchoIsSuppressedBeforeReEncoding() {
        val tracker = ClipboardDedupTracker()
        val fakeWebpBytes = byteArrayOf(
            'R'.code.toByte(), 'I'.code.toByte(), 'F'.code.toByte(), 'F'.code.toByte(),
            0x20, 0x00, 0x00, 0x00,
            'W'.code.toByte(), 'E'.code.toByte(), 'B'.code.toByte(), 'P'.code.toByte(),
            0x11, 0x22, 0x33, 0x44
        )
        // Even if host sent an alternate contentHash header, rawBytesHash is ALSO recorded
        val acceptedHash = acceptRemoteImageForApply(
            rawBytes = fakeWebpBytes,
            contentHash = "deadbeef".repeat(8),
            dedup = tracker
        )
        assertNotNull(acceptedHash)

        // When Android's OnPrimaryClipChangedListener fires for the written .webp file,
        // checkLocalRawImageForPush MUST return null BEFORE decoding/re-encoding to PNG/JPEG!
        assertNull(
            "Remotely applied WebP bytes must be suppressed before bitmap re-encoding",
            checkLocalRawImageForPush(fakeWebpBytes, tracker)
        )

        // Genuine new local WebP image passes rawHash dedup and returns its SHA-256 hash
        val localNewWebp = fakeWebpBytes + byteArrayOf(0x55, 0x66)
        val localHash = checkLocalRawImageForPush(localNewWebp, tracker)
        assertNotNull(localHash)
        assertEquals(VelaClipboardCodec.sha256Hex(localNewWebp), localHash)
    }
}
