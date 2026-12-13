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

    @Test
    fun configureAndStartCodecWithCleanupReleasesMediaCodecOnConfigureOrStartFailure() {
        var releasedOnConfigureFail = 0
        val failedConfigure = configureAndStartCodecWithCleanup(
            create = { "fake-codec-1" },
            attemptCount = 3,
            configureAttempt = { _, _ -> throw IllegalStateException("configure failed") },
            start = { error("start must not be called") },
            release = { releasedOnConfigureFail++ }
        )
        assertNull(failedConfigure)
        assertEquals("Failed configure() must release local MediaCodec instance", 1, releasedOnConfigureFail)

        var releasedOnStartFail = 0
        val failedStart = configureAndStartCodecWithCleanup(
            create = { "fake-codec-2" },
            attemptCount = 3,
            configureAttempt = { _, attempt -> attempt == 1 },
            start = { throw IllegalStateException("start failed") },
            release = { releasedOnStartFail++ }
        )
        assertNull(failedStart)
        assertEquals("Failed start() must release local MediaCodec instance", 1, releasedOnStartFail)

        var releasedOnSuccess = 0
        val succeeded = configureAndStartCodecWithCleanup(
            create = { "fake-codec-3" },
            attemptCount = 3,
            configureAttempt = { _, _ -> true },
            start = {},
            release = { releasedOnSuccess++ }
        )
        assertEquals("fake-codec-3", succeeded)
        assertEquals(0, releasedOnSuccess)
    }

    @Test
    fun synchronousDrainExecutorGuaranteesCodecNullBeforeReturningAndAvoidsSelfDeadlock() {
        val workerThread = java.util.concurrent.atomic.AtomicReference<Thread?>(null)
        val executor = java.util.concurrent.Executors.newSingleThreadExecutor { runnable ->
            Thread(runnable, "test-decode-thread").also { workerThread.set(it) }
        }
        try {
            val drain = SynchronousDrainExecutor(
                isOnWorkerThread = { Thread.currentThread() === workerThread.get() },
                postWork = { r -> executor.submit(r); true }
            )
            val fakeCodec = java.util.concurrent.atomic.AtomicReference<String?>("active-mediacodec")
            val drained = drain.runSync(timeoutMs = 1000L) {
                Thread.sleep(60L)
                fakeCodec.set(null)
            }
            assertTrue("Synchronous drain must complete within timeout", drained)
            assertNull("codec MUST be null before detachSurface returns to surfaceDestroyed", fakeCodec.get())

            // Re-entrant call from the worker thread itself MUST run inline without deadlocking
            val reentrantOk = java.util.concurrent.atomic.AtomicBoolean(false)
            val done = java.util.concurrent.CountDownLatch(1)
            executor.execute {
                val ok = drain.runSync(timeoutMs = 500L) {
                    reentrantOk.set(true)
                }
                assertTrue(ok)
                done.countDown()
            }
            assertTrue(done.await(2, java.util.concurrent.TimeUnit.SECONDS))
            assertTrue(reentrantOk.get())
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun hostSwitchTransitionKeepsNdkActiveAtomicAgainstConcurrentKotlinVideoFrame() {
        val route = VideoDecodeRouteState<FakeSurface>()
        val surface = FakeSurface(id = 9, valid = true)
        assertTrue(route.onSurfaceAvailable(surface, tryAttachNdk = true) { true })

        val enteredSwitch = java.util.concurrent.CountDownLatch(1)
        val allowFinishSwitch = java.util.concurrent.CountDownLatch(1)
        val fallbackObserved = java.util.concurrent.atomic.AtomicReference<VideoFallbackAction<FakeSurface>>()

        val switcher = Thread {
            val outcome = route.withHostSwitchTransition(surface, { it.valid }) {
                enteredSwitch.countDown()
                allowFinishSwitch.await(2, java.util.concurrent.TimeUnit.SECONDS)
                "switched" to true
            }
            assertEquals("switched", outcome)
        }
        switcher.start()
        assertTrue(enteredSwitch.await(2, java.util.concurrent.TimeUnit.SECONDS))

        // Concurrent Tokio onKotlinVideoFrame blocks until host switch finishes atomically
        val tokio = Thread {
            fallbackObserved.set(route.onKotlinVideoFrame { it.valid })
        }
        tokio.start()
        Thread.sleep(30L)
        // Before switch finishes, tokio has not raced past the lock
        assertNull(fallbackObserved.get())
        allowFinishSwitch.countDown()
        switcher.join(2000L)
        tokio.join(2000L)

        // After switch completed with attachedNdk=true, tokio sees ndkActive=true -> cleanly transitions fallback
        assertTrue(fallbackObserved.get()!!.shouldDetachNdk)
    }
}
