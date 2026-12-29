package app.vela.android.transport

import android.view.Surface
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class VelaNativeClientLockTest {

    private class FakeNativeBridge : VelaNativeBridge {
        private val nextHandle = AtomicLong(100L)
        private val liveHandles = ConcurrentHashMap.newKeySet<Long>()
        val useAfterFreeViolations = AtomicInteger(0)
        val totalControlWrites = AtomicInteger(0)
        val totalFastInputs = AtomicInteger(0)
        val totalDisconnects = AtomicInteger(0)
        val totalNdkConfigs = AtomicInteger(0)
        val totalFileAuths = AtomicInteger(0)
        val totalClientAudio = AtomicInteger(0)
        @Volatile
        var lastRebindSameInterface: Boolean? = null
        @Volatile
        var transportRttMs: Int = 14
        @Volatile
        var lastPeerMediaFlags: Int = 0
        @Volatile
        var fakeNdkTelemetry: LongArray? = longArrayOf(42L, 3L, 19L, 1L, 1920L, 1080L, 0L)
        @Volatile
        var lastControlJson: String = ""
        @Volatile
        var currentPathLabel: String? = "p2p-direct:node-abc"
        @Volatile
        var connectHook: (() -> Unit)? = null
        @Volatile
        var afterConnectedHook: ((Long, VelaNativeCallback) -> Unit)? = null
        @Volatile
        var disconnectHook: ((Long) -> Unit)? = null

        @Volatile
        var emitConnectedSynchronously: Boolean = true
        @Volatile
        var fastInputAccepts: Boolean = true
        val recordedFastInputs = java.util.Collections.synchronizedList(ArrayList<String>())
        val recordedFastPackets = java.util.Collections.synchronizedList(ArrayList<FastPacketRecord>())
        @Volatile
        var lastVideoUltraLowLatency: Boolean? = null
        @Volatile
        var lastBoundAaudioHandle: Long = -1L
        @Volatile
        var pendingInboundAudioBytes: Long = 0L
        @Volatile
        var mediaTelemetrySnapshot: LongArray? = null

        data class FastPacketRecord(
            val op: Int,
            val flags: Int,
            val aux: Int,
            val f0: Float,
            val f1: Float,
            val f2: Float,
            val f3: Float,
            val f4: Float
        )

        override fun connect(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            callback: VelaNativeCallback
        ): Long {
            connectHook?.invoke()
            val h = nextHandle.incrementAndGet()
            liveHandles.add(h)
            if (emitConnectedSynchronously) {
                callback.onConnected("192.168.1.10:47890", "a".repeat(64))
            }
            afterConnectedHook?.invoke(h, callback)
            return h
        }

        private fun checkLive(handle: Long): Boolean {
            if (!liveHandles.contains(handle)) {
                useAfterFreeViolations.incrementAndGet()
                return false
            }
            return true
        }

        override fun sendControlJson(handle: Long, jsonBytes: ByteArray): Boolean {
            if (!checkLive(handle)) return false
            lastControlJson = String(jsonBytes, Charsets.UTF_8)
            totalControlWrites.incrementAndGet()
            return true
        }

        override fun sendFile(handle: Long, transferId: Long, filePath: String): Boolean = checkLive(handle)

        override fun setDownloadDir(handle: Long, dirPath: String): Boolean = checkLive(handle)

        override fun attachVideoSurface(handle: Long, surface: Surface): Boolean = checkLive(handle)

        override fun detachVideoSurface(handle: Long) {
            checkLive(handle)
        }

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
        ): Boolean {
            if (!checkLive(handle)) return false
            if (!fastInputAccepts) return false
            recordedFastInputs.add("op=$op,flags=$flags,aux=$aux,f0=$f0,f1=$f1")
            recordedFastPackets.add(FastPacketRecord(op, flags, aux, f0, f1, f2, f3, f4))
            totalFastInputs.incrementAndGet()
            return true
        }

        override fun setVideoUltraLowLatency(handle: Long, enabled: Boolean): Boolean {
            if (!checkLive(handle)) return false
            lastVideoUltraLowLatency = enabled
            return true
        }

        override fun bindDirectAaudioSink(clientHandle: Long, aaudioHandle: Long): Boolean {
            if (!checkLive(clientHandle)) return false
            lastBoundAaudioHandle = aaudioHandle
            return true
        }

        override fun takeInboundAudioBytes(handle: Long): Long {
            if (!checkLive(handle)) return 0L
            val v = pendingInboundAudioBytes
            pendingInboundAudioBytes = 0L
            return v
        }

        override fun getMediaTelemetrySnapshot(handle: Long): LongArray? {
            if (!checkLive(handle)) return null
            return mediaTelemetrySnapshot
        }

        override fun rebindNetwork(handle: Long): Boolean = checkLive(handle)

        override fun rebindNetwork(handle: Long, sameInterface: Boolean): Boolean {
            if (!checkLive(handle)) return false
            lastRebindSameInterface = sameInterface
            return true
        }

        override fun pollNdkTelemetry(handle: Long): LongArray? {
            if (!checkLive(handle)) return null
            return fakeNdkTelemetry?.copyOf()
        }

        override fun getTransportRttMs(handle: Long): Int =
            if (checkLive(handle)) transportRttMs else 0

        override fun setPeerMediaFlags(handle: Long, flags: Int): Boolean {
            if (!checkLive(handle)) return false
            lastPeerMediaFlags = flags
            return true
        }

        override fun setNdkVideoConfig(
            handle: Long,
            targetFps: Int,
            colorRange: Int,
            colorStandard: Int,
            colorTransfer: Int
        ): Boolean {
            if (!checkLive(handle)) return false
            totalNdkConfigs.incrementAndGet()
            return true
        }

        override fun authorizeFileTransfer(handle: Long, transferId: Long, maxSizeBytes: Long): Boolean {
            if (!checkLive(handle)) return false
            totalFileAuths.incrementAndGet()
            return true
        }

        override fun getCurrentPathLabel(handle: Long): String? {
            return if (checkLive(handle)) currentPathLabel else null
        }

        override fun sendClientAudio(
            handle: Long,
            seq: Int,
            ptsUs: Long,
            sampleRate: Int,
            channels: Int,
            payload: ByteArray
        ): Boolean {
            if (!checkLive(handle)) return false
            totalClientAudio.incrementAndGet()
            return true
        }

        override fun disconnect(handle: Long) {
            disconnectHook?.invoke(handle)
            if (!liveHandles.remove(handle)) {
                useAfterFreeViolations.incrementAndGet()
            }
            totalDisconnects.incrementAndGet()
        }

        fun liveCount(): Int = liveHandles.size
    }

    private class FakeRfbBridge : VelaRfbBridge {
        private val nextHandle = AtomicLong(500L)
        private val liveHandles = ConcurrentHashMap.newKeySet<Long>()
        val useAfterFreeViolations = AtomicInteger(0)
        val totalOps = AtomicInteger(0)
        val totalDisconnects = AtomicInteger(0)

        override fun connect(
            endpoints: Array<String>,
            username: String,
            password: String,
            autoTypeUnlock: Boolean,
            callback: VelaRfbCallback
        ): Long {
            val h = nextHandle.incrementAndGet()
            liveHandles.add(h)
            return h
        }

        private fun checkLive(handle: Long) {
            if (!liveHandles.contains(handle)) {
                useAfterFreeViolations.incrementAndGet()
            } else {
                totalOps.incrementAndGet()
            }
        }

        override fun typePasswordUnlock(handle: Long, password: String) = checkLive(handle)
        override fun sendPointer(handle: Long, xNorm: Float, yNorm: Float, buttonMask: Int) = checkLive(handle)
        override fun sendKey(handle: Long, keysym: Int, down: Boolean) = checkLive(handle)
        override fun setPaused(handle: Long, paused: Boolean) = checkLive(handle)

        override fun disconnect(handle: Long) {
            if (!liveHandles.remove(handle)) {
                useAfterFreeViolations.incrementAndGet()
            }
            totalDisconnects.incrementAndGet()
        }

        fun liveCount(): Int = liveHandles.size
    }

    private val noopCallback = object : VelaNativeCallback {
        override fun onConnected(remoteAddr: String, fingerprintHex: String) {}
        override fun onDisconnected(reason: String) {}
        override fun onError(error: String) {}
        override fun onControlJson(json: String) {}
        override fun onVideoFrame(gopId: Int, frameId: Int, ptsUs: Long, width: Int, height: Int, codec: Int, flags: Int, payload: ByteArray) {}
        override fun onStillFrame(gopId: Int, frameId: Int, width: Int, height: Int, format: Int, payload: ByteArray) {}
    }

    private val noopRfbCallback = object : VelaRfbCallback {
        override fun onRfbConnected(width: Int, height: Int, serverName: String) {}
        override fun onRfbFrame(width: Int, height: Int, rgba: ByteArray) {}
        override fun onRfbError(message: String) {}
        override fun onRfbDisconnected(reason: String) {}
    }

    @Test
    fun nativeClientReadWriteLockPreventsUseAfterFreeUnderConcurrentTeardown() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        val stop = AtomicBoolean(false)
        val pool = Executors.newFixedThreadPool(5)
        val ready = CountDownLatch(4)
        val done = CountDownLatch(5)

        repeat(4) { idx ->
            pool.execute {
                ready.countDown()
                while (!stop.get()) {
                    if (idx % 2 == 0) {
                        client.sendFastPointerDelta(1.5f, -0.5f)
                    } else {
                        client.requestKeyframe()
                    }
                }
                done.countDown()
            }
        }

        pool.execute {
            ready.await(2, TimeUnit.SECONDS)
            repeat(80) {
                client.disconnect()
                client.connect(listOf("192.168.1.10:47890"), "", noopCallback)
            }
            client.disconnect()
            stop.set(true)
            done.countDown()
        }

        assertTrue(done.await(10, TimeUnit.SECONDS))
        pool.shutdownNow()

        assertEquals("Zero native UAF violations permitted", 0, bridge.useAfterFreeViolations.get())
        assertEquals("All native handles cleanly released", 0, bridge.liveCount())
        assertTrue(bridge.totalDisconnects.get() >= 81)
        assertTrue(bridge.totalControlWrites.get() + bridge.totalFastInputs.get() > 0)
    }

    @Test
    fun concurrentDisconnectDuringInFlightConnectCleansUpStaleHandle() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        val enteredConnect = CountDownLatch(1)
        val releaseConnect = CountDownLatch(1)
        bridge.connectHook = {
            enteredConnect.countDown()
            releaseConnect.await(3, TimeUnit.SECONDS)
        }

        val connectResult = AtomicBoolean(true)
        val t = Thread {
            connectResult.set(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))
        }
        t.start()
        assertTrue(enteredConnect.await(2, TimeUnit.SECONDS))

        // User exits session while nativeConnectEx is still dialing
        client.disconnect()
        releaseConnect.countDown()
        t.join(3000L)

        assertFalse("In-flight connect superseded by disconnect must return false", connectResult.get())
        assertEquals("Stale handle must be immediately freed", 0, bridge.liveCount())
        assertEquals(0, bridge.useAfterFreeViolations.get())
    }

    @Test
    fun rfbClientReadWriteLockPreventsUseAfterFreeUnderConcurrentTeardown() {
        val bridge = FakeRfbBridge()
        val rfb = VelaRfbClient(bridge)
        assertTrue(rfb.connect(listOf("192.168.1.10:5900"), "user", "pass", false, noopRfbCallback))

        val stop = AtomicBoolean(false)
        val pool = Executors.newFixedThreadPool(4)
        val ready = CountDownLatch(3)
        val done = CountDownLatch(4)

        repeat(3) { idx ->
            pool.execute {
                ready.countDown()
                while (!stop.get()) {
                    when (idx) {
                        0 -> rfb.sendPointer(0.5f, 0.5f, 1)
                        1 -> rfb.sendKeyTap(VelaRfbClient.KEYSYM_RETURN)
                        else -> rfb.setPaused(false)
                    }
                }
                done.countDown()
            }
        }

        pool.execute {
            ready.await(2, TimeUnit.SECONDS)
            repeat(60) {
                rfb.disconnect()
                rfb.connect(listOf("192.168.1.10:5900"), "user", "pass", false, noopRfbCallback)
            }
            rfb.disconnect()
            stop.set(true)
            done.countDown()
        }

        assertTrue(done.await(10, TimeUnit.SECONDS))
        pool.shutdownNow()

        assertEquals(0, bridge.useAfterFreeViolations.get())
        assertEquals(0, bridge.liveCount())
        assertTrue(bridge.totalOps.get() > 0)
    }

    @Test
    fun sendHelloIncludesOptionalPairingTokenAndClientIdOnlyWhenPresent() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        assertTrue(client.sendHello("TestPhone", 1080, 2400, 2, portrait = true))
        val plain = JSONObject(bridge.lastControlJson).getJSONObject("Hello")
        assertFalse(plain.has("pairing_token"))
        assertFalse(plain.has("client_id"))

        assertTrue(
            client.sendHello(
                "TestPhone",
                1080,
                2400,
                2,
                portrait = true,
                pairingToken = "tok-1234",
                clientId = "cid-99"
            )
        )
        val authed = JSONObject(bridge.lastControlJson).getJSONObject("Hello")
        assertEquals("tok-1234", authed.getString("pairing_token"))
        assertEquals("cid-99", authed.getString("client_id"))

        assertTrue(client.sendPing(123456789L))
        val pingObj = JSONObject(bridge.lastControlJson).getJSONObject("Ping")
        assertEquals(123456789L, pingObj.getLong("ts_us"))

        assertTrue(client.setNdkVideoConfig(120, 1, 1, 3))
        assertTrue(client.authorizeFileTransfer(77L, 1024L))
        assertTrue(client.sendClientAudio(1, 20_000L, 48_000, 1, byteArrayOf(1, 2, 3)))
        assertEquals("p2p-direct:node-abc", client.getCurrentPathLabel())
        assertEquals(1, bridge.totalNdkConfigs.get())
        assertEquals(1, bridge.totalFileAuths.get())
        assertEquals(1, bridge.totalClientAudio.get())

        client.disconnect()
        assertFalse(client.setNdkVideoConfig(60, 0, 1, 3))
        assertFalse(client.authorizeFileTransfer(78L, 1024L))
        assertFalse(client.sendClientAudio(2, 40_000L, 48_000, 1, byteArrayOf(4, 5)))
        assertEquals(null, client.getCurrentPathLabel())
        assertEquals(0, bridge.useAfterFreeViolations.get())
    }

    @Test
    fun connectExBuffersEarlyBackgroundCallbacksAndDeliversOnConnectedStrictlyFirst() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        val events = java.util.Collections.synchronizedList(ArrayList<String>())
        val sendHelloOk = AtomicBoolean(false)

        bridge.afterConnectedHook = { _, wrappedCb ->
            // Simulate Rust Tokio ctrl_sess / media_sess firing BEFORE bridge.connect() returns `h`.
            val earlyDone = CountDownLatch(1)
            Thread {
                wrappedCb.onControlJson("""{"HelloAck":{"display_width":1920,"display_height":1080}}""")
                wrappedCb.onVideoFrame(1, 0, 100L, 1920, 1080, 2, 1, byteArrayOf(1, 2, 3))
                wrappedCb.onDisconnected("auth rejected 401")
                earlyDone.countDown()
            }.start()
            assertTrue(earlyDone.await(2, TimeUnit.SECONDS))
        }

        val recordingCallback = object : VelaNativeCallback {
            override fun onConnected(remoteAddr: String, fingerprintHex: String) {
                events.add("connected:$remoteAddr")
                // Handle MUST already be committed so sendHello() succeeds inside onConnected.
                sendHelloOk.set(client.sendHello("TestPhone", 1080, 2400, 2, portrait = true))
            }
            override fun onDisconnected(reason: String) {
                events.add("disconnected:$reason")
            }
            override fun onError(error: String) {
                events.add("error:$error")
            }
            override fun onControlJson(json: String) {
                events.add("control:$json")
            }
            override fun onVideoFrame(
                gopId: Int,
                frameId: Int,
                ptsUs: Long,
                width: Int,
                height: Int,
                codec: Int,
                flags: Int,
                payload: ByteArray
            ) {
                events.add("video:$gopId:$frameId")
            }
            override fun onStillFrame(gopId: Int, frameId: Int, width: Int, height: Int, format: Int, payload: ByteArray) {}
        }

        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", recordingCallback))
        assertTrue("sendHello inside onConnected must observe committed handle", sendHelloOk.get())
        assertEquals(
            listOf(
                "connected:192.168.1.10:47890",
                """control:{"HelloAck":{"display_width":1920,"display_height":1080}}""",
                "video:1:0",
                "disconnected:auth rejected 401"
            ),
            events
        )
        client.disconnect()
        assertEquals(0, bridge.liveCount())
    }

    @Test
    fun closePermanentlyDuringInFlightConnectDropsAllBufferedCallbacksAndFreesHandle() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        val enteredConnect = CountDownLatch(1)
        val releaseConnect = CountDownLatch(1)
        val deliveredEvents = AtomicInteger(0)

        bridge.connectHook = {
            enteredConnect.countDown()
            releaseConnect.await(3, TimeUnit.SECONDS)
        }
        bridge.afterConnectedHook = { _, wrappedCb ->
            wrappedCb.onControlJson("""{"HostCapabilities":{}}""")
            wrappedCb.onDisconnected("closed")
        }

        val recordingCallback = object : VelaNativeCallback {
            override fun onConnected(remoteAddr: String, fingerprintHex: String) { deliveredEvents.incrementAndGet() }
            override fun onDisconnected(reason: String) { deliveredEvents.incrementAndGet() }
            override fun onError(error: String) { deliveredEvents.incrementAndGet() }
            override fun onControlJson(json: String) { deliveredEvents.incrementAndGet() }
            override fun onVideoFrame(gopId: Int, frameId: Int, ptsUs: Long, width: Int, height: Int, codec: Int, flags: Int, payload: ByteArray) {
                deliveredEvents.incrementAndGet()
            }
            override fun onStillFrame(gopId: Int, frameId: Int, width: Int, height: Int, format: Int, payload: ByteArray) {
                deliveredEvents.incrementAndGet()
            }
        }

        val connectResult = AtomicBoolean(true)
        val t = Thread {
            connectResult.set(client.connect(listOf("192.168.1.10:47890"), "", recordingCallback))
        }
        t.start()
        assertTrue(enteredConnect.await(2, TimeUnit.SECONDS))

        client.closePermanently()
        releaseConnect.countDown()
        t.join(3000L)

        assertFalse("connectEx must return false when permanently closed mid-dial", connectResult.get())
        assertEquals("Stale handle must be immediately freed", 0, bridge.liveCount())
        assertEquals("All buffered callbacks on stale connect must be dropped", 0, deliveredEvents.get())
        assertFalse("Subsequent connectEx after closePermanently must abort immediately", client.connect(listOf("192.168.1.10:47890"), "", recordingCallback))
        assertEquals(0, bridge.liveCount())
    }

    @Test
    fun backgroundOnConnectedRacingDrainLoopIsNeverLost() {
        val bridge = FakeNativeBridge()
        bridge.emitConnectedSynchronously = false
        val client = VelaNativeClient(bridge)
        val events = java.util.Collections.synchronizedList(ArrayList<String>())
        val controlFlushStarted = CountDownLatch(1)
        val lateConnectedPosted = CountDownLatch(1)
        var capturedWrapped: VelaNativeCallback? = null

        bridge.afterConnectedHook = { _, wrappedCb ->
            capturedWrapped = wrappedCb
            // Buffer an event BEFORE onConnected has arrived so the drain loop enters `for (ev in batch)`.
            wrappedCb.onControlJson("""{"EarlyControl":true}""")
        }

        val recordingCallback = object : VelaNativeCallback {
            override fun onConnected(remoteAddr: String, fingerprintHex: String) {
                events.add("connected:$remoteAddr")
            }
            override fun onDisconnected(reason: String) {}
            override fun onError(error: String) {}
            override fun onControlJson(json: String) {
                events.add("control:$json")
                // While connectEx is inside the drain loop (BEFORE callbacksReady becomes true),
                // fire wrapped.onConnected from a background thread to verify it is NEVER lost.
                val bg = Thread {
                    capturedWrapped!!.onConnected("192.168.1.55:47890", "b".repeat(64))
                    lateConnectedPosted.countDown()
                }
                bg.start()
                controlFlushStarted.countDown()
                assertTrue(lateConnectedPosted.await(2, TimeUnit.SECONDS))
            }
            override fun onVideoFrame(gopId: Int, frameId: Int, ptsUs: Long, width: Int, height: Int, codec: Int, flags: Int, payload: ByteArray) {}
            override fun onStillFrame(gopId: Int, frameId: Int, width: Int, height: Int, format: Int, payload: ByteArray) {}
        }

        assertTrue(client.connect(listOf("192.168.1.55:47890"), "", recordingCallback))
        assertTrue(controlFlushStarted.await(2, TimeUnit.SECONDS))
        assertTrue(
            "Late background onConnected arriving during drain loop must never be dropped, got: $events",
            events.contains("connected:192.168.1.55:47890")
        )
        client.disconnect()
        assertEquals(0, bridge.liveCount())
    }

    @Test
    fun disconnectReleasesWriteLockBeforeNativeBarrierDrainPreventingAbbaDeadlock() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        val enteredNativeDisconnect = CountDownLatch(1)
        val callbackDone = CountDownLatch(1)
        val callbackAcquiredReadLock = AtomicBoolean(false)
        val callbackControlSent = AtomicBoolean(true)

        // Simulate Rust `nativeDisconnect` -> `CallbackBarrier::drain()` blocking until an
        // in-flight JNI callback finishes.
        bridge.disconnectHook = {
            enteredNativeDisconnect.countDown()
            assertTrue(
                "ABBA deadlock: native disconnect barrier timed out waiting for in-flight callback",
                callbackDone.await(1, TimeUnit.SECONDS)
            )
        }

        // Simulate an in-flight JNI callback that already passed the `closingCount` fast check
        // right before `disconnect()` started and now enters `handleLock.readLock()` + calls
        // `detachVideoSurface()` / `sendControlJson()`.
        val callbackThread = Thread {
            if (enteredNativeDisconnect.await(1, TimeUnit.SECONDS)) {
                val rl = client.handleLock.readLock()
                rl.lock()
                try {
                    callbackAcquiredReadLock.set(true)
                } finally {
                    rl.unlock()
                }
                client.detachVideoSurface()
                callbackControlSent.set(client.sendControlJson("""{"Ping":{"ts_us":1}}"""))
                callbackDone.countDown()
            }
        }
        callbackThread.start()

        val disconnectDone = CountDownLatch(1)
        val disconnectErr = java.util.concurrent.atomic.AtomicReference<Throwable?>(null)
        val disconnectThread = Thread {
            try {
                client.disconnect()
            } catch (t: Throwable) {
                disconnectErr.set(t)
            } finally {
                disconnectDone.countDown()
            }
        }
        disconnectThread.start()

        assertTrue(
            "disconnect() must complete within 1s without ABBA deadlock",
            disconnectDone.await(1, TimeUnit.SECONDS)
        )
        callbackThread.join(1000L)
        assertEquals("Unexpected error during disconnect", null, disconnectErr.get())
        assertTrue("In-flight callback must acquire handleLock.readLock without deadlock", callbackAcquiredReadLock.get())
        assertFalse("sendControlJson during teardown must safely return false", callbackControlSent.get())
        assertEquals("Zero native UAF violations permitted", 0, bridge.useAfterFreeViolations.get())
        assertEquals("Native handle must be cleanly released", 0, bridge.liveCount())
    }

    @Test
    fun closePermanentlyReleasesWriteLockBeforeNativeBarrierDrain() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        val enteredDrain = CountDownLatch(1)
        val callbackDone = CountDownLatch(1)
        val readLockOk = AtomicBoolean(false)

        bridge.disconnectHook = {
            enteredDrain.countDown()
            assertTrue(callbackDone.await(1, TimeUnit.SECONDS))
        }

        val callbackThread = Thread {
            if (enteredDrain.await(1, TimeUnit.SECONDS)) {
                val rl = client.handleLock.readLock()
                rl.lock()
                try {
                    readLockOk.set(true)
                } finally {
                    rl.unlock()
                }
                client.detachVideoSurface()
                callbackDone.countDown()
            }
        }
        callbackThread.start()

        val closeDone = CountDownLatch(1)
        Thread {
            client.closePermanently()
            closeDone.countDown()
        }.start()

        assertTrue(closeDone.await(1, TimeUnit.SECONDS))
        callbackThread.join(1000L)
        assertTrue(readLockOk.get())
        assertTrue(client.isPermanentlyClosed)
        assertFalse(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))
        assertEquals(0, bridge.useAfterFreeViolations.get())
        assertEquals(0, bridge.liveCount())
    }

    @Test
    fun overlappingDisconnectsKeepClosingCountActiveAndSendFileProgressEncodesError() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        assertTrue(
            client.sendFileProgress(
                transferId = 9001L,
                bytesDone = 1024L,
                totalBytes = 2048L,
                done = true,
                error = "SHA-256 verification failed"
            )
        )
        val fp = JSONObject(bridge.lastControlJson).getJSONObject("FileProgress")
        assertEquals(9001L, fp.getLong("transfer_id"))
        assertEquals(1024L, fp.getLong("bytes_done"))
        assertEquals(2048L, fp.getLong("total_bytes"))
        assertTrue(fp.getBoolean("done"))
        assertEquals("SHA-256 verification failed", fp.getString("error"))

        val firstEnteredDrain = CountDownLatch(1)
        val releaseFirstDrain = CountDownLatch(1)
        bridge.disconnectHook = {
            firstEnteredDrain.countDown()
            releaseFirstDrain.await(2, TimeUnit.SECONDS)
        }

        val firstDone = CountDownLatch(1)
        Thread {
            client.disconnect()
            firstDone.countDown()
        }.start()
        assertTrue(firstEnteredDrain.await(1, TimeUnit.SECONDS))

        // Second overlapping disconnect finishes immediately (handle already 0L),
        // without prematurely clearing `closingCount` while disconnect #1 is still draining.
        client.disconnect()
        assertFalse("Writes must remain gated while first disconnect still drains", client.sendPing(42L))

        releaseFirstDrain.countDown()
        assertTrue(firstDone.await(1, TimeUnit.SECONDS))
        assertEquals(0, bridge.useAfterFreeViolations.get())
        assertEquals(0, bridge.liveCount())
    }

    @Test
    fun saturatedFastInputCoalescesPointerDeltasAndReplacesMovesWithZeroStream0Fallback() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        // Simulate Rust fast_input_tx saturation (sendFastInput returns false):
        bridge.fastInputAccepts = false
        client.sendFastPointerDelta(3.5f, -1.5f, inputSeq = 10, rawRelative = true)
        client.sendFastPointerDelta(6.5f, 4.5f, inputSeq = 11, rawRelative = true)
        assertEquals(
            "Saturated sendFastPointerDelta must NEVER fall back to Stream-0 JSON control stream",
            0,
            bridge.totalControlWrites.get()
        )
        assertEquals(0, bridge.totalFastInputs.get())

        // Once queue drains, next delta flushes coalesced total (3.5 + 6.5 + 2.0 = 12.0, -1.5 + 4.5 - 1.0 = 2.0)
        // preserving caller inputSeq (12) and POINTER_DELTA_FLAG_RAW_RELATIVE (0x01) so Rust FastInputSender
        // remains the single source of truth for cumulative stamping & input_echo_seq stays synchronized!
        bridge.fastInputAccepts = true
        client.sendFastPointerDelta(2.0f, -1.0f, inputSeq = 12, rawRelative = true)
        assertEquals(0, bridge.totalControlWrites.get())
        assertEquals(
            listOf("op=2,flags=1,aux=12,f0=12.0,f1=2.0"),
            bridge.recordedFastInputs.toList()
        )
        val firstDelta = bridge.recordedFastPackets.last()
        assertEquals(0.0f, firstDelta.f2, 0.0001f)
        assertEquals(0.0f, firstDelta.f3, 0.0001f)

        // Saturated absolute PointerMove replaces stale pending move in place without Stream-0 fallback,
        // and flushes cleanly right before a discrete sendPointerButton click!
        bridge.recordedFastInputs.clear()
        bridge.fastInputAccepts = false
        client.sendFastPointerMove(0.20f, 0.30f, inputSeq = 21)
        client.sendFastPointerMove(0.75f, 0.85f, inputSeq = 22)
        assertEquals("Saturated sendFastPointerMove must NEVER write Stream-0 JSON", 0, bridge.totalControlWrites.get())

        bridge.fastInputAccepts = true
        client.sendPointerButton(0.75f, 0.85f, "Left", down = true, useCurrentPos = false)
        assertEquals(
            listOf("op=1,flags=0,aux=22,f0=0.75,f1=0.85"),
            bridge.recordedFastInputs.toList()
        )
        assertEquals(1, bridge.totalControlWrites.get())

        client.disconnect()
        assertEquals(0, bridge.useAfterFreeViolations.get())
        assertEquals(0, bridge.liveCount())
    }

    @Test
    fun wave1bTransportHelpersRespectHandleLockAndEncodeMediaFlags() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        assertTrue(client.sendMediaCapabilitiesV2(supportsUnlockedStillOverlay = false))
        val caps = JSONObject(bridge.lastControlJson).getJSONObject("MediaCapabilitiesV2")
        assertFalse(caps.getBoolean("supports_unlocked_still_overlay"))
        assertEquals(VelaNativeClient.DEFAULT_MEDIA_FLAGS, caps.getInt("media_flags"))

        assertTrue(client.setPeerMediaFlags(VelaNativeClient.DEFAULT_MEDIA_FLAGS))
        assertEquals(VelaNativeClient.DEFAULT_MEDIA_FLAGS, bridge.lastPeerMediaFlags)
        assertEquals(14, client.getTransportRttMs())

        assertTrue(client.rebindNetwork(sameInterface = true))
        assertEquals(true, bridge.lastRebindSameInterface)
        assertTrue(client.rebindNetwork(sameInterface = false))
        assertEquals(false, bridge.lastRebindSameInterface)

        val scratch = LongArray(7)
        assertTrue(client.pollNdkTelemetryInto(scratch))
        assertEquals(42L, scratch[0])
        assertEquals(1920L, scratch[4])
        assertEquals(1080L, scratch[5])
        assertFalse("Array smaller than 7 must fail safely", client.pollNdkTelemetryInto(LongArray(4)))

        client.disconnect()
        assertEquals(0, client.getTransportRttMs())
        assertFalse(client.setPeerMediaFlags(0x07))
        assertFalse(client.rebindNetwork(sameInterface = true))
        assertFalse(client.pollNdkTelemetryInto(scratch))
        assertEquals(0, bridge.useAfterFreeViolations.get())
        assertEquals(0, bridge.liveCount())
    }

    @Test
    fun pointerDeltaPreservesCallerInputSeqAndRawRelativeFlagForRustSingleSourceOfTruth() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        // Kotlin passes rawRelative flag & caller inputSeq cleanly without duplicating cumulative state
        client.sendFastPointerDelta(10.5f, -4.25f, inputSeq = 42, rawRelative = false)
        client.sendFastPointerDelta(10.0f, 2.0f, inputSeq = 43, rawRelative = true)
        assertEquals(2, bridge.recordedFastPackets.size)
        val p1 = bridge.recordedFastPackets[0]
        assertEquals(VelaNativeClient.FAST_INPUT_OP_POINTER_DELTA, p1.op)
        assertEquals(0, p1.flags)
        assertEquals(42, p1.aux)
        assertEquals(10.5f, p1.f0, 0.0001f)
        assertEquals(-4.25f, p1.f1, 0.0001f)
        assertEquals(0f, p1.f2, 0.0001f)
        assertEquals(0f, p1.f3, 0.0001f)

        val p2 = bridge.recordedFastPackets[1]
        assertEquals(VelaNativeClient.POINTER_DELTA_FLAG_RAW_RELATIVE, p2.flags)
        assertEquals(43, p2.aux)
        assertEquals(10.0f, p2.f0, 0.0001f)
        assertEquals(2.0f, p2.f1, 0.0001f)

        client.disconnect()
    }

    @Test
    fun fastInputOp6And7GatedOnExtV3WithPendingMotionFlushAndFull32BitModifiers() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        // Peer ext_version = 2 -> PointerButton and Key MUST stay on Stream-0 JSON
        client.peerExtVersion = 2
        client.sendPointerButton(0.25f, 0.75f, "Right", down = true, useCurrentPos = true)
        client.sendKey(0x24, 0x0002_0001, down = true)
        assertEquals(0, bridge.recordedFastPackets.size)
        assertEquals(2, bridge.totalControlWrites.get())

        // Peer ext_version = 3 -> PointerButton (op=6) and Key (op=7) use fast input,
        // flushing pending pointer motion first!
        client.peerExtVersion = 3
        bridge.fastInputAccepts = false
        client.sendFastPointerMove(0.4f, 0.6f, inputSeq = 9)
        bridge.fastInputAccepts = true
        client.sendPointerButton(0.25f, 0.75f, "Right", down = true, useCurrentPos = true)
        assertEquals(2, bridge.recordedFastPackets.size)
        assertEquals(VelaNativeClient.FAST_INPUT_OP_POINTER_MOVE, bridge.recordedFastPackets[0].op)
        val btn = bridge.recordedFastPackets[1]
        assertEquals(VelaNativeClient.FAST_INPUT_OP_POINTER_BUTTON, btn.op)
        assertEquals(
            VelaNativeClient.FAST_INPUT_FLAG_DOWN or VelaNativeClient.FAST_INPUT_FLAG_USE_CURRENT_POS,
            btn.flags
        )
        assertEquals(1, btn.aux) // Right = 1
        assertEquals(0.25f, btn.f0, 0.0001f)
        assertEquals(0.75f, btn.f1, 0.0001f)

        // Key (op=7) flushes pending delta and preserves full unsigned 32-bit modifiers (0xDEAD_BEEF)
        bridge.recordedFastPackets.clear()
        bridge.fastInputAccepts = false
        client.sendFastPointerDelta(3.0f, -2.0f)
        bridge.fastInputAccepts = true
        val fullMods = 0xDEAD_BEEF.toInt()
        client.sendKey(0x24, fullMods, down = false)
        assertEquals(2, bridge.recordedFastPackets.size)
        assertEquals(VelaNativeClient.FAST_INPUT_OP_POINTER_DELTA, bridge.recordedFastPackets[0].op)
        val key = bridge.recordedFastPackets[1]
        assertEquals(VelaNativeClient.FAST_INPUT_OP_KEY, key.op)
        assertEquals(0, key.flags)
        assertEquals(0x24, key.aux)
        assertEquals(0xBEEF.toFloat(), key.f0, 0.0001f)
        assertEquals(0xDEAD.toFloat(), key.f1, 0.0001f)
        assertEquals(2, bridge.totalControlWrites.get())

        // Disconnect resets peerExtVersion back to 0
        client.disconnect()
        assertEquals(0, client.peerExtVersion)
    }

    @Test
    fun clientMediaTelemetryFormattingAndNewNativeWrappersMatchRustContract() {
        val bridge = FakeNativeBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("192.168.1.10:47890"), "", noopCallback))

        assertTrue(client.setVideoUltraLowLatency(true))
        assertEquals(true, bridge.lastVideoUltraLowLatency)

        assertTrue(client.bindDirectAaudioSink(777L))
        assertEquals(777L, bridge.lastBoundAaudioHandle)

        bridge.pendingInboundAudioBytes = 4096L
        assertEquals(4096L, client.takeInboundAudioBytes())
        assertEquals(0L, client.takeInboundAudioBytes())

        val snapshot = longArrayOf(1L, 1L, 2L, 15L, 3200L, 120L, 1L, 1L, 95L, 4L, 1024L, 3L)
        bridge.mediaTelemetrySnapshot = snapshot
        val fetched = client.getMediaTelemetrySnapshot()
        assertNotNull(fetched)

        // Defense-in-depth: MUST drop ClientMediaTelemetry when peerExtVersion < 3 (e.g. v0.8.6 ext_v2 peer)
        client.peerExtVersion = 2
        assertFalse(client.sendClientMediaTelemetry(fetched!!))
        assertEquals(0, bridge.totalControlWrites.get())

        client.peerExtVersion = VelaNativeClient.PROTOCOL_EXTENSION_VERSION_V3
        assertTrue(client.sendClientMediaTelemetry(fetched))
        assertEquals(1, bridge.totalControlWrites.get())

        val root = JSONObject(bridge.lastControlJson)
        val body = root.getJSONObject("ClientMediaTelemetry")
        assertTrue(body.getBoolean("ndk_decoder_active"))
        assertTrue(body.getBoolean("ultra_low_latency_active"))
        assertEquals(2, body.getInt("feeder_queue_depth"))
        assertEquals(15, body.getInt("playout_delay_ms_x10"))
        assertEquals(3200, body.getInt("decode_time_us_p95"))
        assertEquals(120, body.getInt("rendered_fps"))
        assertTrue(body.getBoolean("aaudio_direct_bound"))
        assertTrue(body.getBoolean("aaudio_exclusive"))
        assertEquals(95, body.getInt("aaudio_ring_ms_x10"))
        assertEquals(4L, body.getLong("aaudio_underruns"))
        assertEquals(1024L, body.getLong("pointer_delta_dgram_sent"))
        assertEquals(3L, body.getLong("pointer_delta_stream_sent"))

        // Short snapshot safely rejected
        assertFalse(client.sendClientMediaTelemetry(longArrayOf(1L, 2L)))

        client.disconnect()
    }
}
