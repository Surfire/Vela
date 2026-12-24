package app.vela.android

import android.os.Looper
import android.view.Surface
import app.vela.android.session.ActiveSessionOwnership
import app.vela.android.session.HostSessionSpec
import app.vela.android.session.MultiHostSessionHub
import app.vela.android.session.SessionStateStore
import app.vela.android.session.VelaNativeClientTransport
import app.vela.android.transport.VelaNativeCallback
import app.vela.android.transport.VelaNativeClient
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.util.ReflectionHelpers
import org.robolectric.util.ReflectionHelpers.ClassParameter
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class WindowsUnlockRecoveryTest {
    private val activity = Robolectric.buildActivity(SessionActivity::class.java).get()
    private val main = shadowOf(Looper.getMainLooper())
    private val state: SessionStateStore = ReflectionHelpers.getField(activity, "sessionStore")
    private val dials = LinkedBlockingQueue<VelaNativeCallback>()
    private val bridge = SessionLifecycleAndSecurityTest.CountingBridge { dials.add(it) }
    private val hub = MultiHostSessionHub<Surface>(transportFactory = {
        val client = VelaNativeClient(bridge)
        VelaNativeClientTransport(client) to client
    })
    private val spec = HostSessionSpec("win", "PC", "windows")
    private val timeout = "unlock probe timeout"
    private val owner = ActiveSessionOwnership.default.claim {}

    init {
        ReflectionHelpers.setField(activity, "sessionHub", hub)
        ReflectionHelpers.setField(activity, "sessionOwnershipToken", owner)
    }

    @After
    fun close() {
        hub.closeAll()
        ActiveSessionOwnership.default.releaseIfOwner(owner)
    }

    // Exercise the real activity, connection gates, unlock sender and main queue.
    // Only the JNI boundary is replaced. Waiting for the IO dispatcher does not
    // advance the paused looper clock or trigger a delayed reconnect.
    private fun handshake(): VelaNativeCallback {
        val callback = checkNotNull(dials.poll(2, TimeUnit.SECONDS))
        callback.onConnected("direct", "")
        callback.onControlJson("""{"HelloAck":{"display_width":1280,"display_height":720}}""")
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2)
        do {
            main.idle()
        } while (!hub.activeSlot!!.isConnected && System.nanoTime() < deadline)
        assertTrue(state.current.isConnected)
        return callback
    }

    private fun connectAndUnlock(): VelaNativeCallback {
        hub.openOrGetSlot(spec, makeActive = true)
        ReflectionHelpers.callInstanceMethod<Unit>(
            activity, "initiateConnectForSlot",
            ClassParameter.from(String::class.java, spec.hostId),
            ClassParameter.from(Boolean::class.javaPrimitiveType!!, true)
        )
        main.idle()
        val callback = handshake()
        callback.onControlJson("""{"HostCapabilities":{"host_os":"windows"}}""")
        callback.onControlJson("""{"DesktopStateV2":{"state":"pre_logon","can_send_sas":true}}""")
        callback.onNdkFirstFrame(1280, 720)
        main.idle()
        ReflectionHelpers.callInstanceMethod<Unit>(
            activity, "submitQuicUnlockRequest",
            ClassParameter.from(String::class.java, ""),
            ClassParameter.from(String::class.java, "fixture"),
            ClassParameter.from(Boolean::class.javaPrimitiveType!!, true)
        )
        return callback
    }

    @Test
    fun confirmedTimeoutStartsOneDialWithoutAnotherTimerAndWaitsForFreshOutput() {
        val previous = connectAndUnlock()
        assertEquals(1, bridge.unlockRequests.get())
        val slot = hub.activeSlot!!
        previous.onDisconnected(timeout)
        main.idle()
        assertEquals("probe timeout should not wait another backoff interval", 2, slot.connectGeneration)
        assertEquals(1, slot.reconnectBackoff.attemptCount)
        assertTrue(state.current.isSessionHandoffReconnecting)
        assertTrue(state.current.hasFirstFrame)
        assertFalse(state.current.isConnected)
        val callback = handshake()
        previous.onNdkFirstFrame(1280, 720)
        main.idle()
        assertTrue(state.current.isSessionHandoffReconnecting)
        callback.onNdkFirstFrame(1280, 720)
        main.idle()
        assertFalse(state.current.isSessionHandoffReconnecting)
        assertEquals(2, bridge.connectCalls.get())
        assertEquals("must never replay the unlock", 1, bridge.unlockRequests.get())
    }

    @Test
    fun normalHandoffStillWaitsForTheHostToRestart() {
        connectAndUnlock().onDisconnected("session handoff")
        main.idle()
        assertTrue(state.current.isSessionHandoffReconnecting)
        assertEquals(1, hub.activeSlot!!.connectGeneration)
        assertEquals(1, hub.activeSlot!!.reconnectBackoff.attemptCount)
    }

    @Test
    fun authenticationFailurePreventsAnyRetry() {
        connectAndUnlock().onDisconnected("401 unauthorized")
        main.idle()
        assertTrue(hub.activeSlot!!.authRejected)
        assertTrue(hub.activeSlot!!.reconnectBackoff.isCancelled)
        assertEquals(0, hub.activeSlot!!.reconnectBackoff.attemptCount)
    }

    @Test
    fun rejectionQueuedBeforeTimeoutPreventsFastDial() {
        val previous = connectAndUnlock()
        previous.onControlJson("""{"UnlockSessionResponse":{"request_id":1,"accepted":false}}""")
        previous.onDisconnected(timeout)
        main.idle()
        assertFalse(state.current.isSessionHandoffReconnecting)
        assertEquals(1, hub.activeSlot!!.connectGeneration)
    }

    @Test
    fun queuedTimeoutDoesNotRearmCancelledRetries() {
        connectAndUnlock().onDisconnected(timeout)
        val slot = hub.activeSlot!!
        slot.reconnectBackoff.cancel()
        main.idle()
        assertTrue(slot.reconnectBackoff.isCancelled)
        assertEquals(0, slot.reconnectBackoff.attemptCount)
    }

    @Test
    fun lateTimeoutCannotDisconnectReopenedSlotWithSameGeneration() {
        val previous = connectAndUnlock()
        hub.closeSlot("win")
        connectAndUnlock()
        previous.onDisconnected(timeout)
        main.idle()
        assertTrue(hub.activeSlot!!.isConnected)
        assertEquals(0, hub.activeSlot!!.reconnectBackoff.attemptCount)
    }
}
