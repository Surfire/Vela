package app.vela.android.session

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ThumbnailBudgetAndCacheTest {

    @Test
    fun boundedLruCacheEvictsByEntryCountAndByteCapDeterministically() {
        val cache = BoundedThumbnailCache<String, String>(maxEntries = 3, maxBytes = 100L)

        assertTrue(cache.put("a", "img-a", 30L))
        assertTrue(cache.put("b", "img-b", 30L))
        assertTrue(cache.put("c", "img-c", 30L))
        assertEquals(3, cache.size)
        assertEquals(90L, cache.currentBytes)
        assertEquals(0L, cache.evictionCount)

        // Touch "a" so "b" becomes least recently used
        assertEquals("img-a", cache["a"])

        // Adding "d" (30B) exceeds both maxEntries(3) and maxBytes(100) -> evicts "b" first
        assertTrue(cache.put("d", "img-d", 30L))
        assertNull(cache["b"])
        assertEquals("img-a", cache["a"])
        assertEquals("img-c", cache["c"])
        assertEquals("img-d", cache["d"])
        assertEquals(3, cache.size)
        assertEquals(90L, cache.currentBytes)
        assertEquals(1L, cache.evictionCount)

        // Adding a larger 60B entry "e" must evict multiple LRU items ("c", then "d") to stay <= 100B
        assertTrue(cache.put("e", "img-e", 60L))
        assertTrue(cache.currentBytes <= 100L)
        assertEquals("img-e", cache["e"])

        // Single entry exceeding maxBytes is rejected WITHOUT wiping existing valid previews
        val prevSnapshot = cache.snapshot()
        assertFalse(cache.put("huge", "too-big", 101L))
        assertEquals(prevSnapshot, cache.snapshot())

        // putIfAbsent must NEVER overwrite a newer live preview
        assertFalse(cache.putIfAbsent("e", "stale-disk-preview", 10L))
        assertEquals("img-e", cache["e"])
    }

    @Test
    fun budgeterEnforcesVisibilityAwareCapsAndSubsampling() {
        val budgeter = ThumbnailRequestBudgeter()

        val warmup = budgeter.planDisplayThumbnailRequest(
            hostId = "mac-1",
            connectGeneration = 1,
            isVisible = false,
            visibleCount = 6,
            viewportMaxEdgePx = 1080
        )
        assertEquals(ThumbnailRequestBudgeter.WARMUP_DISPLAY_ITEMS, warmup.budget.maxItems)
        assertEquals(ThumbnailRequestBudgeter.WARMUP_DISPLAY_THUMB_DIM_PX, warmup.budget.maxWidth)
        assertEquals(ThumbnailRequestBudgeter.WARMUP_DISPLAY_RESPONSE_ENCODED_BYTES, warmup.budget.maxTotalEncodedBytes)

        val visible = budgeter.planDisplayThumbnailRequest(
            hostId = "mac-1",
            connectGeneration = 1,
            isVisible = true,
            visibleCount = 4,
            viewportMaxEdgePx = 1440
        )
        assertEquals(4, visible.budget.maxItems)
        assertEquals(ThumbnailRequestBudgeter.MAX_DISPLAY_THUMB_DIM_PX, visible.budget.maxWidth)
        assertEquals(ThumbnailRequestBudgeter.MAX_DISPLAY_RESPONSE_ENCODED_BYTES, visible.budget.maxTotalEncodedBytes)
        assertTrue(visible.tag.requestToken > warmup.tag.requestToken)

        assertEquals(1, ThumbnailRequestBudgeter.computeInSampleSize(720, 480, 720, 720))
        assertEquals(2, ThumbnailRequestBudgeter.computeInSampleSize(1440, 960, 720, 720))
        assertEquals(4, ThumbnailRequestBudgeter.computeInSampleSize(2880, 1800, 720, 720))
    }

    @Test
    fun rejectsStaleRequestTokenWrongGenerationAndCrossHostResponsesWithoutWipingValidPreviews() {
        val budgeter = ThumbnailRequestBudgeter()
        val displayCache = BoundedThumbnailCache<String, String>(maxEntries = 8, maxBytes = 1024L)
        val windowCache = BoundedThumbnailCache<Int, String>(maxEntries = 8, maxBytes = 1024L)

        // Request #1 and Request #2 for host-a display previews (gen 1)
        val req1 = budgeter.planDisplayThumbnailRequest("host-a", connectGeneration = 1, isVisible = true)
        val req2 = budgeter.planDisplayThumbnailRequest("host-a", connectGeneration = 1, isVisible = true)

        // Valid response for req2 commits cleanly
        val inserted2 = displayCache.putAllIfValid(mapOf("display:host-a:virtual" to ("live-v2" to 100L))) {
            budgeter.isResponseValid(req2.tag, activeHostId = "host-a", currentSlotGeneration = 1, requireActiveHost = false)
        }
        assertEquals(1, inserted2)
        assertEquals("live-v2", displayCache["display:host-a:virtual"])

        // Late response for superseded req1 MUST be rejected and NEVER overwrite live-v2!
        val inserted1 = displayCache.putAllIfValid(mapOf("display:host-a:virtual" to ("stale-v1" to 100L))) {
            budgeter.isResponseValid(req1.tag, activeHostId = "host-a", currentSlotGeneration = 1, requireActiveHost = false)
        }
        assertEquals(0, inserted1)
        assertEquals("live-v2", displayCache["display:host-a:virtual"])

        // Reconnect bumps connectGeneration to 2 -> req2 (gen 1) is now stale and rejected!
        assertFalse(
            budgeter.isResponseValid(req2.tag, activeHostId = "host-a", currentSlotGeneration = 2, requireActiveHost = false)
        )

        // Window thumbnails are strictly scoped to the active host: switching from host-a -> host-b
        // must reject late host-a window thumbnails without bleeding into host-b's cache.
        val winReqA = budgeter.planWindowThumbnailRequest("host-a", connectGeneration = 1, isVisible = true)
        val winReqB = budgeter.planWindowThumbnailRequest("host-b", connectGeneration = 3, isVisible = true)

        val insertedB = windowCache.putAllIfValid(mapOf(42 to ("win-b-42" to 80L))) {
            budgeter.isResponseValid(winReqB.tag, activeHostId = "host-b", currentSlotGeneration = 3, requireActiveHost = true)
        }
        assertEquals(1, insertedB)

        val crossHostInserted = windowCache.putAllIfValid(mapOf(42 to ("bleed-from-a" to 80L))) {
            budgeter.isResponseValid(winReqA.tag, activeHostId = "host-b", currentSlotGeneration = 1, requireActiveHost = true)
        }
        assertEquals(0, crossHostInserted)
        assertEquals("win-b-42", windowCache[42])

        // Invalidating host-b rejects any further late decodes for winReqB
        budgeter.invalidateHost("host-b")
        assertFalse(
            budgeter.isResponseValid(winReqB.tag, activeHostId = "host-b", currentSlotGeneration = 3, requireActiveHost = true)
        )
    }
}
