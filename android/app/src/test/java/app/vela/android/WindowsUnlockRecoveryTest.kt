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
import org.junit.Assert.assertNull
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
    private val spec = HostSessionSpec("win", "PC", "windows", lanIp = "192.0.2.1")
    private val direct = "${spec.lanIp}:${spec.port}"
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
        callback.onConnected(direct, "")
        callback.onControlJson("""{"HelloAck":{"display_width":1280,"display_height":720}}""")
        val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2)
        do {
            main.idle()
        } while (!hub.activeSlot!!.isConnected && System.nanoTime() < deadline)
        assertTrue(state.current.isConnected)
        return callback
    }

    private fun connect(hostOs: String = "windows"): VelaNativeCallback {
        hub.openOrGetSlot(spec.copy(hostOs = hostOs), makeActive = true)
        ReflectionHelpers.callInstanceMethod<Unit>(
            activity, "initiateConnect",
            ClassParameter.from(Boolean::class.javaPrimitiveType!!, true)
        )
        main.idle()
        val callback = handshake()
        callback.onControlJson("""{"HostCapabilities":{"host_os":"$hostOs"}}""")
        callback.onControlJson("""{"ProtocolExtensionCapabilities":{"version":2,"supports_desktop_state_v2":true}}""")
        callback.onNdkFirstFrame(1280, 720)
        main.idle()
        return callback
    }

    private fun submitUnlock() {
        ReflectionHelpers.callInstanceMethod<Unit>(
            activity, "submitQuicUnlockRequest",
            ClassParameter.from(String::class.java, ""),
            ClassParameter.from(String::class.java, "fixture"),
            ClassParameter.from(Boolean::class.javaPrimitiveType!!, true)
        )
    }

    private fun connectAndUnlock(): VelaNativeCallback {
        val callback = connect()
        callback.onControlJson("""{"DesktopStateV2":{"state":"pre_logon","desktop_name":"Winlogon","can_send_sas":true}}""")
        main.idle()
        submitUnlock()
        return callback
    }

    @Test
    fun lockedDefaultAllowsOnlyManualSasUntilWinlogon() {
        val callback = connect()
        fun desktop(name: String, sas: Boolean) {
            callback.onControlJson("""{"DesktopStateV2":{"state":"locked","desktop_name":"$name","can_capture_secure_desktop":true,"can_send_sas":$sas}}""")
            main.idle()
        }
        desktop("Default", false)
        ReflectionHelpers.callInstanceMethod<Unit>(activity, "sendWindowsSas")
        desktop("Default", true)
        submitUnlock()
        assertEquals(0, bridge.unlockRequests.get())
        assertTrue(bridge.sasTransitions.isEmpty())
        ReflectionHelpers.callInstanceMethod<Unit>(activity, "sendWindowsSas")
        assertEquals(listOf(true, false), bridge.sasTransitions)
        submitUnlock()
        assertEquals(0, bridge.unlockRequests.get())
        desktop("Winlogon", true)
        submitUnlock()
        assertEquals(1, bridge.unlockRequests.get())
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
        assertNull(bridge.handoffAddr)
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
        main.idleFor(250, TimeUnit.MILLISECONDS)
        handshake()
        assertEquals(direct, bridge.handoffAddr)
    }

    @Test
    fun ordinaryCloseAndMacHandoffDoNotPassWindowsHandoffAddress() {
        connect().onDisconnected("closed")
        main.idleFor(1200, TimeUnit.MILLISECONDS)
        handshake()
        assertNull(bridge.handoffAddr)
        hub.closeSlot(spec.hostId)
        connect("macos").onDisconnected("session handoff")
        main.idleFor(250, TimeUnit.MILLISECONDS)
        handshake()
        assertNull(bridge.handoffAddr)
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
