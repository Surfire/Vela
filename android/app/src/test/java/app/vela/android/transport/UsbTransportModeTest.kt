package app.vela.android.transport

import android.content.SharedPreferences
import android.view.Surface
import app.vela.android.prefs.VelaAppPrefs
import app.vela.android.session.SessionStateStore
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress
import java.net.ServerSocket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class UsbTransportModeTest {

    @Test
    fun fromPrefKeyParsesCaseInsensitivelyAndFallsBackToAuto() {
        assertEquals(UsbTransportMode.AUTO, UsbTransportMode.fromPrefKey("auto"))
        assertEquals(UsbTransportMode.USB_ONLY, UsbTransportMode.fromPrefKey("usb_only"))
        assertEquals(UsbTransportMode.WIRELESS_FIRST, UsbTransportMode.fromPrefKey("wireless_first"))
        assertEquals(UsbTransportMode.USB_ONLY, UsbTransportMode.fromPrefKey("  USB_ONLY  "))
        assertEquals(UsbTransportMode.WIRELESS_FIRST, UsbTransportMode.fromPrefKey("Wireless_First"))
        assertEquals(UsbTransportMode.AUTO, UsbTransportMode.fromPrefKey(null))
        assertEquals(UsbTransportMode.AUTO, UsbTransportMode.fromPrefKey(""))
        assertEquals(UsbTransportMode.AUTO, UsbTransportMode.fromPrefKey("invalid_mode"))

        // Cross-boundary JNI ABI contract with core/vela-ffi/src/android_jni.rs
        assertEquals(0, UsbTransportMode.AUTO.jniCode)
        assertEquals(1, UsbTransportMode.USB_ONLY.jniCode)
        assertEquals(2, UsbTransportMode.WIRELESS_FIRST.jniCode)
    }

    @Test
    fun shouldAutoSwitchToUsbGuardsModePathLockStateAndAttachEpochDeduplication() {
        // AUTO on wireless + unlocked + fresh attach epoch -> switches
        for (wirelessKind in listOf(
            ConnectionPathKind.LAN_DIRECT,
            ConnectionPathKind.TAILSCALE_DIRECT,
            ConnectionPathKind.P2P_DIRECT,
            ConnectionPathKind.P2P_RELAY,
            ConnectionPathKind.REMOTE_DIRECT
        )) {
            assertTrue(
                "AUTO should auto-switch from $wirelessKind on fresh USB attach",
                UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                    mode = UsbTransportMode.AUTO,
                    isConnected = true,
                    currentPathKind = wirelessKind,
                    remoteScreenLocked = false,
                    attachEpoch = 1L,
                    lastAutoSwitchedEpoch = 0L
                )
            )
        }

        // USB_ONLY on wireless + unlocked + fresh attach epoch -> switches
        assertTrue(
            UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                mode = UsbTransportMode.USB_ONLY,
                isConnected = true,
                currentPathKind = ConnectionPathKind.LAN_DIRECT,
                remoteScreenLocked = false,
                attachEpoch = 2L,
                lastAutoSwitchedEpoch = 1L
            )
        )

        // WIRELESS_FIRST never auto-switches to USB
        assertFalse(
            UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                mode = UsbTransportMode.WIRELESS_FIRST,
                isConnected = true,
                currentPathKind = ConnectionPathKind.LAN_DIRECT,
                remoteScreenLocked = false,
                attachEpoch = 1L,
                lastAutoSwitchedEpoch = 0L
            )
        )

        // Already on USB wired -> no redundant reconnect
        assertFalse(
            UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                mode = UsbTransportMode.AUTO,
                isConnected = true,
                currentPathKind = ConnectionPathKind.USB_WIRED,
                remoteScreenLocked = false,
                attachEpoch = 1L,
                lastAutoSwitchedEpoch = 0L
            )
        )

        // Disconnected or remote lock screen active -> do not disrupt
        assertFalse(
            UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                mode = UsbTransportMode.AUTO,
                isConnected = false,
                currentPathKind = ConnectionPathKind.LAN_DIRECT,
                remoteScreenLocked = false,
                attachEpoch = 1L,
                lastAutoSwitchedEpoch = 0L
            )
        )
        assertFalse(
            UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                mode = UsbTransportMode.AUTO,
                isConnected = true,
                currentPathKind = ConnectionPathKind.LAN_DIRECT,
                remoteScreenLocked = true,
                attachEpoch = 1L,
                lastAutoSwitchedEpoch = 0L
            )
        )

        // Epoch deduplication prevents reconnect loops if plugged into a different PC or after fallback
        assertFalse(
            UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                mode = UsbTransportMode.AUTO,
                isConnected = true,
                currentPathKind = ConnectionPathKind.LAN_DIRECT,
                remoteScreenLocked = false,
                attachEpoch = 3L,
                lastAutoSwitchedEpoch = 3L
            )
        )
        assertFalse(
            UsbAutoSwitchPolicy.shouldAutoSwitchToUsb(
                mode = UsbTransportMode.AUTO,
                isConnected = true,
                currentPathKind = ConnectionPathKind.LAN_DIRECT,
                remoteScreenLocked = false,
                attachEpoch = 2L,
                lastAutoSwitchedEpoch = 3L
            )
        )
    }

    @Test
    fun shouldReconnectAfterModeChangeMatchesExpectedTransitions() {
        // Never reconnect when not connected
        for (mode in UsbTransportMode.entries) {
            for (kind in ConnectionPathKind.entries) {
                assertFalse(
                    UsbAutoSwitchPolicy.shouldReconnectAfterModeChange(
                        newMode = mode,
                        isConnected = false,
                        currentPathKind = kind
                    )
                )
            }
        }

        // Switching to USB_ONLY or AUTO while on wireless triggers reconnect to attempt USB
        assertTrue(
            UsbAutoSwitchPolicy.shouldReconnectAfterModeChange(
                newMode = UsbTransportMode.USB_ONLY,
                isConnected = true,
                currentPathKind = ConnectionPathKind.LAN_DIRECT
            )
        )
        assertTrue(
            UsbAutoSwitchPolicy.shouldReconnectAfterModeChange(
                newMode = UsbTransportMode.AUTO,
                isConnected = true,
                currentPathKind = ConnectionPathKind.P2P_RELAY
            )
        )

        // Already on USB -> selecting USB_ONLY or AUTO does not unnecessarily reconnect
        assertFalse(
            UsbAutoSwitchPolicy.shouldReconnectAfterModeChange(
                newMode = UsbTransportMode.USB_ONLY,
                isConnected = true,
                currentPathKind = ConnectionPathKind.USB_WIRED
            )
        )
        assertFalse(
            UsbAutoSwitchPolicy.shouldReconnectAfterModeChange(
                newMode = UsbTransportMode.AUTO,
                isConnected = true,
                currentPathKind = ConnectionPathKind.USB_WIRED
            )
        )

        // Switching to WIRELESS_FIRST reconnects iff currently on USB_WIRED
        assertTrue(
            UsbAutoSwitchPolicy.shouldReconnectAfterModeChange(
                newMode = UsbTransportMode.WIRELESS_FIRST,
                isConnected = true,
                currentPathKind = ConnectionPathKind.USB_WIRED
            )
        )
        assertFalse(
            UsbAutoSwitchPolicy.shouldReconnectAfterModeChange(
                newMode = UsbTransportMode.WIRELESS_FIRST,
                isConnected = true,
                currentPathKind = ConnectionPathKind.LAN_DIRECT
            )
        )
    }

    @Test
    fun resolveConnectInputsStripsEndpointsAndDisablesP2pOnlyInUsbOnlyMode() {
        val sampleEndpoints = listOf("192.168.1.10:47890", "100.64.0.5:47890")

        val (usbOnlyEndpoints, usbOnlyP2p) = UsbAutoSwitchPolicy.resolveConnectInputs(
            mode = UsbTransportMode.USB_ONLY,
            endpoints = sampleEndpoints,
            p2pEnabled = true
        )
        assertTrue("USB_ONLY must strip all wireless/LAN endpoints", usbOnlyEndpoints.isEmpty())
        assertFalse("USB_ONLY must disable P2P", usbOnlyP2p)

        val (autoEndpoints, autoP2p) = UsbAutoSwitchPolicy.resolveConnectInputs(
            mode = UsbTransportMode.AUTO,
            endpoints = sampleEndpoints,
            p2pEnabled = true
        )
        assertEquals(sampleEndpoints, autoEndpoints)
        assertTrue(autoP2p)

        val (wirelessEndpoints, wirelessP2p) = UsbAutoSwitchPolicy.resolveConnectInputs(
            mode = UsbTransportMode.WIRELESS_FIRST,
            endpoints = sampleEndpoints,
            p2pEnabled = false
        )
        assertEquals(sampleEndpoints, wirelessEndpoints)
        assertFalse(wirelessP2p)
    }

    @Test
    fun velaAppPrefsPersistsUsbTransportModeAndLoadsIntoHomeSnapshot() {
        val prefs = InMemorySharedPreferences()

        assertEquals(UsbTransportMode.AUTO, VelaAppPrefs.getUsbTransportMode(prefs))
        assertEquals(UsbTransportMode.AUTO, VelaAppPrefs.loadHomeSnapshot(prefs).usbTransportMode)

        VelaAppPrefs.setUsbTransportMode(prefs, UsbTransportMode.USB_ONLY)
        assertEquals(UsbTransportMode.USB_ONLY, VelaAppPrefs.getUsbTransportMode(prefs))
        assertEquals(UsbTransportMode.USB_ONLY, VelaAppPrefs.loadHomeSnapshot(prefs).usbTransportMode)

        VelaAppPrefs.setUsbTransportMode(prefs, UsbTransportMode.WIRELESS_FIRST)
        assertEquals(UsbTransportMode.WIRELESS_FIRST, VelaAppPrefs.getUsbTransportMode(prefs))
        assertEquals(UsbTransportMode.WIRELESS_FIRST, VelaAppPrefs.loadHomeSnapshot(prefs).usbTransportMode)

        // Corrupt/unknown value falls back safely to AUTO
        prefs.edit().putString("usb_transport_mode", "corrupt_value").apply()
        assertEquals(UsbTransportMode.AUTO, VelaAppPrefs.getUsbTransportMode(prefs))
        assertEquals(UsbTransportMode.AUTO, VelaAppPrefs.loadHomeSnapshot(prefs).usbTransportMode)
    }

    @Test
    fun velaNativeClientForwardsUsbModeJniCodeThroughBridge() {
        val recordedModes = ArrayList<Int>()
        val recordedEndpoints = ArrayList<List<String>>()
        val recordedP2p = ArrayList<Boolean>()
        val recordedHandoffs = ArrayList<String?>()

        val bridge = object : VelaNativeBridge {
            override fun connect(
                endpoints: Array<String>,
                pinnedFingerprint: String,
                p2pEndpointId: String,
                p2pEnabled: Boolean,
                customRelayUrl: String,
                callback: VelaNativeCallback
            ): Long = connect(
                endpoints,
                pinnedFingerprint,
                p2pEndpointId,
                p2pEnabled,
                customRelayUrl,
                UsbTransportMode.AUTO,
                null,
                callback
            )

            override fun connect(
                endpoints: Array<String>,
                pinnedFingerprint: String,
                p2pEndpointId: String,
                p2pEnabled: Boolean,
                customRelayUrl: String,
                usbTransportMode: UsbTransportMode,
                handoffAddr: String?,
                callback: VelaNativeCallback
            ): Long {
                recordedHandoffs.add(handoffAddr)
                recordedModes.add(usbTransportMode.jniCode)
                recordedEndpoints.add(endpoints.toList())
                recordedP2p.add(p2pEnabled)
                callback.onConnected("127.0.0.1:47891", "f".repeat(64))
                return 42L
            }

            override fun sendControlJson(handle: Long, jsonBytes: ByteArray): Boolean = true
            override fun sendFile(handle: Long, transferId: Long, filePath: String): Boolean = true
            override fun setDownloadDir(handle: Long, dirPath: String): Boolean = true
            override fun attachVideoSurface(handle: Long, surface: Surface): Boolean = true
            override fun detachVideoSurface(handle: Long) {}
            override fun sendFastInput(
                handle: Long,
                op: Int,
                flags: Int,
                aux: Int,
                f0: Float,
                f1: Float,
                f2: Float,
                f3: Float,
                f4: Float
            ): Boolean = true
            override fun rebindNetwork(handle: Long): Boolean = true
            override fun pollNdkTelemetry(handle: Long): LongArray? = null
            override fun disconnect(handle: Long) {}
        }

        val noopCallback = object : VelaNativeCallback {
            override fun onConnected(remoteAddr: String, fingerprintHex: String) {}
            override fun onDisconnected(reason: String) {}
            override fun onError(error: String) {}
            override fun onControlJson(json: String) {}
            override fun onVideoFrame(
                gopId: Int,
                frameId: Int,
                ptsUs: Long,
                width: Int,
                height: Int,
                codec: Int,
                flags: Int,
                payload: ByteArray
            ) {}
            override fun onStillFrame(
                gopId: Int,
                frameId: Int,
                width: Int,
                height: Int,
                format: Int,
                payload: ByteArray
            ) {}
        }

        val client = VelaNativeClient(bridge)

        // Default connectEx -> AUTO (jniCode = 0)
        assertTrue(
            client.connectEx(
                endpoints = listOf("192.168.1.5:47890"),
                pinnedFingerprint = "",
                p2pEndpointId = "node-1",
                p2pEnabled = true,
                customRelayUrl = "",
                callback = noopCallback
            )
        )
        // Explicit USB_ONLY (jniCode = 1) with resolved empty endpoints & p2p=false
        val (usbEndpoints, usbP2p) = UsbAutoSwitchPolicy.resolveConnectInputs(
            mode = UsbTransportMode.USB_ONLY,
            endpoints = listOf("192.168.1.5:47890"),
            p2pEnabled = true
        )
        assertTrue(
            client.connectEx(
                endpoints = usbEndpoints,
                pinnedFingerprint = "",
                p2pEndpointId = "node-1",
                p2pEnabled = usbP2p,
                customRelayUrl = "",
                callback = noopCallback,
                usbTransportMode = UsbTransportMode.USB_ONLY
            )
        )
        // Explicit WIRELESS_FIRST (jniCode = 2)
        assertTrue(
            client.connectEx(
                endpoints = listOf("192.168.1.5:47890"),
                pinnedFingerprint = "",
                p2pEndpointId = "node-1",
                p2pEnabled = true,
                customRelayUrl = "",
                callback = noopCallback,
                usbTransportMode = UsbTransportMode.WIRELESS_FIRST,
                handoffAddr = "192.168.1.5:47890"
            )
        )
        client.disconnect()

        assertEquals(listOf(null, null, "192.168.1.5:47890"), recordedHandoffs)

        assertEquals(listOf(0, 1, 2), recordedModes)
        assertEquals(
            listOf(listOf("192.168.1.5:47890"), emptyList(), listOf("192.168.1.5:47890")),
            recordedEndpoints
        )
        assertEquals(listOf(true, false, true), recordedP2p)
    }

    @Test
    fun sessionStateStoreTracksUsbModeAndOverridesUsbOnlyFailureMessage() {
        val store = SessionStateStore()
        assertEquals(UsbTransportMode.AUTO, store.current.usbTransportMode)

        store.setUsbTransportMode(UsbTransportMode.USB_ONLY)
        assertEquals(UsbTransportMode.USB_ONLY, store.current.usbTransportMode)

        // Even after a raw Rust onConnectionError populates lastError, USB_ONLY override wins.
        store.onConnectionError("Connection refused (os error 111)")
        store.onInitialConnectFailed(
            port = 47890,
            overrideStatusText = UsbAutoSwitchPolicy.USB_ONLY_CONNECT_FAILED_MESSAGE
        )
        assertTrue(store.current.reconnectExhausted)
        assertEquals(UsbAutoSwitchPolicy.USB_ONLY_CONNECT_FAILED_MESSAGE, store.current.statusText)

        // Bridge interruption error formats distinctly and overrides statusText cleanly.
        val eofMessage = UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("USB ADB bridge closed by peer (EOF)")
        store.onConnectionError(eofMessage)
        store.onInitialConnectFailed(
            port = 47890,
            overrideStatusText = eofMessage
        )
        assertEquals(UsbAutoSwitchPolicy.USB_ONLY_BRIDGE_INTERRUPTED_MESSAGE, store.current.statusText)
    }

    @Test
    fun probeBridgeSocketAliveReturnsFalseWhenPortIsClosed() {
        val closedPort = ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { it.localPort }
        assertFalse(
            "Closed TCP port must probe as not alive",
            UsbAutoSwitchPolicy.probeBridgeSocketAlive(
                host = "127.0.0.1",
                port = closedPort,
                connectTimeoutMs = 150,
                eofCheckMs = 35
            )
        )
    }

    @Test
    fun probeBridgeSocketAliveReturnsFalseOnImmediateAdbdEof() {
        ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
            val acceptedLatch = CountDownLatch(1)
            val acceptThread = Thread {
                try {
                    // Simulate stale adbd: accept local TCP and immediately send FIN/EOF.
                    server.accept().use {
                        acceptedLatch.countDown()
                    }
                } catch (_: Throwable) {
                    acceptedLatch.countDown()
                }
            }.apply {
                isDaemon = true
                start()
            }

            try {
                assertFalse(
                    "Stale adbd reverse listener closing immediately with FIN/EOF must probe false",
                    UsbAutoSwitchPolicy.probeBridgeSocketAlive(
                        host = "127.0.0.1",
                        port = server.localPort,
                        connectTimeoutMs = 200,
                        eofCheckMs = 100
                    )
                )
                assertTrue("ServerSocket should have accepted probe connection", acceptedLatch.await(1, TimeUnit.SECONDS))
            } finally {
                acceptThread.join(1000)
            }
        }
    }

    @Test
    fun probeBridgeSocketAliveReturnsTrueWhenBridgeStaysOpenPastEofWindow() {
        ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
            val releaseLatch = CountDownLatch(1)
            val acceptThread = Thread {
                try {
                    // Simulate live QUIC-over-TCP bridge: accept and wait for client Initial without writing.
                    server.accept().use {
                        releaseLatch.await(2, TimeUnit.SECONDS)
                    }
                } catch (_: Throwable) {
                    // Ignore teardown errors
                }
            }.apply {
                isDaemon = true
                start()
            }

            try {
                assertTrue(
                    "Healthy bridge staying open past eofCheckMs must probe true",
                    UsbAutoSwitchPolicy.probeBridgeSocketAlive(
                        host = "127.0.0.1",
                        port = server.localPort,
                        connectTimeoutMs = 200,
                        eofCheckMs = 40
                    )
                )
            } finally {
                releaseLatch.countDown()
                acceptThread.join(1000)
            }
        }
    }

    @Test
    fun formatUsbOnlyFailureMessageDistinguishesRefusedFromBridgeInterruption() {
        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_CONNECT_FAILED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("Connection refused (os error 111)")
        )
        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_CONNECT_FAILED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage(null)
        )
        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_CONNECT_FAILED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("")
        )
        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_CONNECT_FAILED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("   ")
        )

        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_BRIDGE_INTERRUPTED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("USB ADB bridge closed by peer (EOF)")
        )
        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_BRIDGE_INTERRUPTED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("TLS error: QUIC handshake timed out")
        )
        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_BRIDGE_INTERRUPTED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("Broken pipe (os error 32)")
        )
        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_BRIDGE_INTERRUPTED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("Connection RESET by peer")
        )
        assertEquals(
            UsbAutoSwitchPolicy.USB_ONLY_BRIDGE_INTERRUPTED_MESSAGE,
            UsbAutoSwitchPolicy.formatUsbOnlyFailureMessage("unexpected eof while reading frame")
        )
    }

    @Test
    fun shouldThrottleManualRetryEnforcesDebounceWindowAndAllowsEdgeCases() {
        // First tap (lastManualRetryMs == 0) is always allowed
        assertFalse(UsbAutoSwitchPolicy.shouldThrottleManualRetry(nowMs = 1000L, lastManualRetryMs = 0L))

        // Rapid burst taps within [0, 600) ms are throttled
        assertTrue(UsbAutoSwitchPolicy.shouldThrottleManualRetry(nowMs = 1000L, lastManualRetryMs = 1000L))
        assertTrue(UsbAutoSwitchPolicy.shouldThrottleManualRetry(nowMs = 1190L, lastManualRetryMs = 1000L))
        assertTrue(UsbAutoSwitchPolicy.shouldThrottleManualRetry(nowMs = 1599L, lastManualRetryMs = 1000L))

        // At and beyond 600ms is allowed
        assertFalse(UsbAutoSwitchPolicy.shouldThrottleManualRetry(nowMs = 1600L, lastManualRetryMs = 1000L))
        assertFalse(UsbAutoSwitchPolicy.shouldThrottleManualRetry(nowMs = 2500L, lastManualRetryMs = 1000L))

        // Clock rollback (negative delta) is allowed
        assertFalse(UsbAutoSwitchPolicy.shouldThrottleManualRetry(nowMs = 900L, lastManualRetryMs = 1000L))
    }

    private class InMemorySharedPreferences : SharedPreferences {
        private val data = LinkedHashMap<String, Any?>()

        override fun getAll(): MutableMap<String, *> = HashMap(data)
        override fun getString(key: String?, defValue: String?): String? = data[key] as? String ?: defValue
        @Suppress("UNCHECKED_CAST")
        override fun getStringSet(key: String?, defValues: MutableSet<String>?): MutableSet<String>? =
            data[key] as? MutableSet<String> ?: defValues
        override fun getInt(key: String?, defValue: Int): Int = data[key] as? Int ?: defValue
        override fun getLong(key: String?, defValue: Long): Long = data[key] as? Long ?: defValue
        override fun getFloat(key: String?, defValue: Float): Float = data[key] as? Float ?: defValue
        override fun getBoolean(key: String?, defValue: Boolean): Boolean = data[key] as? Boolean ?: defValue
        override fun contains(key: String?): Boolean = data.containsKey(key)

        override fun edit(): SharedPreferences.Editor = object : SharedPreferences.Editor {
            private val pending = LinkedHashMap<String, Any?>()
            private var clearAll = false

            override fun putString(key: String?, value: String?) = apply { if (key != null) pending[key] = value }
            override fun putStringSet(key: String?, values: MutableSet<String>?) = apply {
                if (key != null) pending[key] = values
            }
            override fun putInt(key: String?, value: Int) = apply { if (key != null) pending[key] = value }
            override fun putLong(key: String?, value: Long) = apply { if (key != null) pending[key] = value }
            override fun putFloat(key: String?, value: Float) = apply { if (key != null) pending[key] = value }
            override fun putBoolean(key: String?, value: Boolean) = apply { if (key != null) pending[key] = value }
            override fun remove(key: String?) = apply { if (key != null) pending[key] = REMOVED }
            override fun clear() = apply { clearAll = true }

            override fun commit(): Boolean {
                apply()
                return true
            }

            override fun apply() {
                if (clearAll) data.clear()
                for ((k, v) in pending) {
                    if (v === REMOVED) data.remove(k) else data[k] = v
                }
            }
        }

        override fun registerOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) {}
        override fun unregisterOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) {}

        companion object {
            private val REMOVED = Any()
        }
    }
}
