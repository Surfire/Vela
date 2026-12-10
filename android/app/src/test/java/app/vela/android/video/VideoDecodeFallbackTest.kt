package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class VideoDecodeFallbackTest {

    private data class FakeSurface(val id: Int, var valid: Boolean = true)

    @Test
    fun ndkFallbackAtomicallyClearsNdkAndReattachesSurfaceOnce() {
        val route = VideoDecodeRouteState<FakeSurface>()
        val surface = FakeSurface(id = 1)

        // Surface attaches in NDK mode once connected
        val attachedNdk = route.onSurfaceAvailable(surface, tryAttachNdk = true) { true }
        assertTrue(attachedNdk)
        assertTrue(route.ndkActive)
        assertSame(surface, route.activeSurface)

        // Deferred AMediaCodec_configure fails on first IDR -> Rust invokes Kotlin onVideoFrame
        val firstFallback = route.onKotlinVideoFrame { it.valid }
        assertTrue("Must detach NDK decoder before Kotlin claims surface", firstFallback.shouldDetachNdk)
        assertSame("Must re-attach active surface to Kotlin presenter", surface, firstFallback.surfaceToReattachToKotlin)
        assertFalse("ndkActive must clear so still frames & Kotlin path stay active", route.ndkActive)

        // Subsequent Kotlin video frames must not redundantly re-attach or detach
        val secondFrame = route.onKotlinVideoFrame { it.valid }
        assertFalse(secondFrame.shouldDetachNdk)
        assertNull(secondFrame.surfaceToReattachToKotlin)
        assertFalse(route.ndkActive)
    }

    @Test
    fun ndkFallbackSkipsInvalidOrDestroyedSurfaceSafely() {
        val route = VideoDecodeRouteState<FakeSurface>()
        val surface = FakeSurface(id = 2, valid = true)
        assertTrue(route.onSurfaceAvailable(surface, tryAttachNdk = true) { true })

        // Surface invalidated right before fallback frame arrives
        surface.valid = false
        val fallback = route.onKotlinVideoFrame { it.valid }
        assertTrue(fallback.shouldDetachNdk)
        assertNull("Invalid surface must not be re-attached", fallback.surfaceToReattachToKotlin)
        assertFalse(route.ndkActive)

        // Surface destroyed clears both activeSurface and ndkActive
        val surface3 = FakeSurface(id = 3, valid = true)
        assertTrue(route.onSurfaceAvailable(surface3, tryAttachNdk = true) { true })
        assertTrue(route.onSurfaceDestroyed())
        assertFalse(route.ndkActive)
        assertNull(route.activeSurface)
        val afterDestroy = route.onKotlinVideoFrame { it.valid }
        assertFalse(afterDestroy.shouldDetachNdk)
        assertNull(afterDestroy.surfaceToReattachToKotlin)
    }

    @Test
    fun disconnectClearsNdkOwnershipWhilePreservingSurfaceForReconnect() {
        val route = VideoDecodeRouteState<FakeSurface>()
        val surface = FakeSurface(id = 4)
        assertTrue(route.onSurfaceAvailable(surface, tryAttachNdk = true) { true })

        assertTrue(route.onDisconnected())
        assertFalse(route.ndkActive)
        assertSame("Surface remains available for automatic reconnect", surface, route.activeSurface)
        assertFalse("Repeated disconnect is idempotent", route.onDisconnected())

        // Reconnect can attach NDK cleanly on the preserved surface
        val reattached = route.onSurfaceAvailable(route.activeSurface!!, tryAttachNdk = true) { true }
        assertTrue(reattached)
        assertTrue(route.ndkActive)
        assertEquals(4, route.activeSurface?.id)
    }

    @Test
    fun surfaceChangedOnSameSurfaceShortCircuitsWithoutReattachingActiveNdk() {
        val route = VideoDecodeRouteState<FakeSurface>()
        val surface = FakeSurface(id = 5)
        var attachCalls = 0

        assertTrue(route.onSurfaceAvailable(surface, tryAttachNdk = true) { attachCalls++; true })
        assertEquals(1, attachCalls)
        assertTrue(route.ndkActive)

        // Repeated surfaceChanged on the exact same Surface must NOT detach/re-attach NDK (-EBUSY race)
        assertTrue(route.onSurfaceAvailable(surface, tryAttachNdk = true) { attachCalls++; true })
        assertEquals(1, attachCalls)
        assertTrue(route.ndkActive)

        // A genuinely new Surface instance MUST trigger a fresh attach
        val surface2 = FakeSurface(id = 6)
        assertTrue(route.onSurfaceAvailable(surface2, tryAttachNdk = true) { attachCalls++; true })
        assertEquals(2, attachCalls)
        assertSame(surface2, route.activeSurface)
    }
}
