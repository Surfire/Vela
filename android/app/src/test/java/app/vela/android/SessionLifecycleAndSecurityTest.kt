package app.vela.android

import app.vela.android.prefs.SavedVelaHost
import app.vela.android.security.VelaCredentialVault
import app.vela.android.session.HostSessionSlot
import app.vela.android.session.HostSessionSpec
import app.vela.android.session.HostSessionTransport
import app.vela.android.session.MultiHostSessionHub
import app.vela.android.transport.VelaNativeBridge
import app.vela.android.transport.VelaNativeCallback
import app.vela.android.transport.VelaNativeClient
import android.view.Surface
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

class SessionLifecycleAndSecurityTest {

    private class CountingBridge : VelaNativeBridge {
        val connectCalls = AtomicInteger(0)
        val liveHandles = AtomicInteger(0)

        override fun connect(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            callback: VelaNativeCallback
        ): Long {
            connectCalls.incrementAndGet()
            liveHandles.incrementAndGet()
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
        override fun disconnect(handle: Long) {
            liveHandles.decrementAndGet()
        }
    }

    private class NoopTransport : HostSessionTransport<String> {
        var detachedCount = 0
        override fun attachVideoSurface(surface: String): Boolean = true
        override fun detachVideoSurface() { detachedCount++ }
        override fun sendVideoStreamControl(paused: Boolean): Boolean = true
        override fun sendDisplayTarget(target: String): Boolean = true
        override fun sendAudioControl(enabled: Boolean): Boolean = true
        override fun sendAudioMicControl(micEnabled: Boolean): Boolean = true
        override fun requestKeyframe(): Boolean = true
        override fun sendPing(tsUs: Long): Boolean = true
        override fun sendDisconnect(): Boolean = true
        override fun disconnect() {}
    }

    @Test
    fun postOnDestroyDuringTeardownWaitNeverCallsNativeConnectEx() {
        val teardownExecutor = Executors.newSingleThreadExecutor()
        val bridge = CountingBridge()
        val nativeClient = VelaNativeClient(bridge)
        val latchEntered = CountDownLatch(1)
        val releaseTeardown = CountDownLatch(1)
        val isDestroyed = AtomicBoolean(false)
        val intentionalDisconnect = AtomicBoolean(false)

        try {
            // Occupy sessionTeardownExecutor with a latched teardown task
            teardownExecutor.execute {
                latchEntered.countDown()
                releaseTeardown.await(3, TimeUnit.SECONDS)
            }
            assertTrue(latchEntered.await(2, TimeUnit.SECONDS))

            val dialThreadStarted = CountDownLatch(1)
            val dialFinished = CountDownLatch(1)
            val dialAttempted = AtomicBoolean(false)

            val dialThread = Thread {
                dialThreadStarted.countDown()
                val canDial = SessionConnectGate.awaitTeardownAndShouldDial(
                    teardownExecutor = teardownExecutor,
                    timeoutMs = 1500L
                ) {
                    !intentionalDisconnect.get() && !isDestroyed.get() && !nativeClient.isPermanentlyClosed
                }
                if (canDial) {
                    dialAttempted.set(true)
                    nativeClient.connectEx(
                        endpoints = listOf("192.168.1.10:47890"),
                        pinnedFingerprint = "",
                        p2pEndpointId = "",
                        p2pEnabled = false,
                        customRelayUrl = "",
                        callback = object : VelaNativeCallback {
                            override fun onConnected(remoteAddr: String, fingerprintHex: String) {}
                            override fun onDisconnected(reason: String) {}
                            override fun onError(error: String) {}
                            override fun onControlJson(json: String) {}
                            override fun onVideoFrame(gopId: Int, frameId: Int, ptsUs: Long, width: Int, height: Int, codec: Int, flags: Int, payload: ByteArray) {}
                            override fun onStillFrame(gopId: Int, frameId: Int, width: Int, height: Int, format: Int, payload: ByteArray) {}
                        }
                    )
                }
                dialFinished.countDown()
            }
            dialThread.start()
            assertTrue(dialThreadStarted.await(2, TimeUnit.SECONDS))
            Thread.sleep(30L)

            // Simulate SessionActivity.onDestroy() firing BEFORE teardown latch releases
            intentionalDisconnect.set(true)
            isDestroyed.set(true)
            nativeClient.markPermanentlyClosed()
            releaseTeardown.countDown()

            assertTrue(dialFinished.await(3, TimeUnit.SECONDS))
            assertFalse("connectEx must never be attempted after onDestroy", dialAttempted.get())
            assertEquals("nativeConnectEx must never be invoked", 0, bridge.connectCalls.get())
            assertEquals("liveHandles must remain 0", 0, bridge.liveHandles.get())
        } finally {
            teardownExecutor.shutdownNow()
        }
    }

    @Test
    fun staleGenerationCallbacksCannotMutateNewerGenerationSlotOrDetachSurface() {
        val transport = NoopTransport()
        val hub = MultiHostSessionHub<String>(
            isSurfaceValid = { true },
            transportFactory = { transport to null }
        )
        val slot = hub.openOrGetSlot(HostSessionSpec("mac-1", "Mac", "macos"), makeActive = true)!!
        val gen1 = ++slot.connectGeneration
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "ok", currentSurface = "surf-1")
        assertTrue(slot.surfaceAttached)

        // Roaming or manual reconnect advances slot to generation 2
        val gen2 = ++slot.connectGeneration
        assertFalse("Generation 1 callback must be rejected", SlotGenerationGate.isCurrent(slot, gen1))
        assertTrue("Generation 2 callback must be accepted", SlotGenerationGate.isCurrent(slot, gen2))

        // Simulate stale gen-1 onError / onDisconnected handler checking SlotGenerationGate
        if (SlotGenerationGate.isCurrent(hub.getSlot("mac-1"), gen1)) {
            hub.onSlotDisconnected("mac-1")
        }
        assertTrue("Gen-2 slot must remain connected with surface attached", slot.isConnected)
        assertTrue(slot.surfaceAttached)
        assertEquals(0, transport.detachedCount)
    }

    @Test
    fun biometricUnlockRejectsReplayAfterUnlockOrHostSwitchAndZeroWipesChars() {
        val hub = MultiHostSessionHub<String>(
            isSurfaceValid = { true },
            transportFactory = { NoopTransport() to null }
        )
        val hostA = hub.openOrGetSlot(HostSessionSpec("host-a", "Mac A", "macos"), makeActive = true)!!
        val hostB = hub.openOrGetSlot(HostSessionSpec("host-b", "Win B", "windows"), makeActive = false)!!
        hub.onSlotConnected("host-a", "192.168.1.10:47890", "ok")
        hub.onSlotConnected("host-b", "192.168.1.20:47890", "ok")
        hostA.remoteLocked = true

        // Case 1: Host A unlocks locally (ScreenLockState locked=false) while BiometricPrompt was open
        hostA.remoteLocked = false
        val charsAfterUnlock = "SuperSecretPass1!".toCharArray()
        var deliveredCount = 0
        val okAfterUnlock = BiometricUnlockGate.deliverOrWipe(
            passwordChars = charsAfterUnlock,
            canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                targetHostId = hostA.hostId,
                targetSlot = hostA,
                activeHostId = hub.activeHostId,
                currentSlotForTarget = hub.getSlot(hostA.hostId),
                isRemoteLockedUi = false,
                intentionalDisconnect = false,
                isFinishing = false,
                isDestroyed = false
            )
        ) {
            deliveredCount++
        }
        assertFalse("Unlocked host must reject biometric password replay", okAfterUnlock)
        assertEquals(0, deliveredCount)
        assertTrue("Password CharArray must be unconditionally zero-wiped", charsAfterUnlock.all { it == '\u0000' })

        // Case 2: Host A stays locked, but user switches activeHostId to Host B before BiometricPrompt returns
        hostA.remoteLocked = true
        hostB.remoteLocked = true
        hub.switchToHost("host-b")
        val charsAfterSwitch = "HostAPassword2!".toCharArray()
        val okAfterSwitch = BiometricUnlockGate.deliverOrWipe(
            passwordChars = charsAfterSwitch,
            canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                targetHostId = hostA.hostId,
                targetSlot = hostA,
                activeHostId = hub.activeHostId,
                currentSlotForTarget = hub.getSlot(hostA.hostId),
                isRemoteLockedUi = true,
                intentionalDisconnect = false,
                isFinishing = false,
                isDestroyed = false
            )
        ) {
            deliveredCount++
        }
        assertFalse("Switching active host to Host B must reject Host A credential replay", okAfterSwitch)
        assertEquals(0, deliveredCount)
        assertTrue("Password CharArray must be unconditionally zero-wiped on host mismatch", charsAfterSwitch.all { it == '\u0000' })

        // Case 3: Active locked Host A delivers cleanly
        hub.switchToHost("host-a")
        val validChars = "ValidUnlock3!".toCharArray()
        val okValid = BiometricUnlockGate.deliverOrWipe(
            passwordChars = validChars,
            canDeliver = BiometricUnlockGate.canDeliverUnlockedCredential(
                targetHostId = hostA.hostId,
                targetSlot = hostA,
                activeHostId = hub.activeHostId,
                currentSlotForTarget = hub.getSlot(hostA.hostId),
                isRemoteLockedUi = true,
                intentionalDisconnect = false,
                isFinishing = false,
                isDestroyed = false
            )
        ) { chars ->
            deliveredCount++
            VelaCredentialVault.wipeChars(chars)
        }
        assertTrue(okValid)
        assertEquals(1, deliveredCount)
        assertTrue(validChars.all { it == '\u0000' })
    }

    @Test
    fun hostDeletionResolvesBothPersistedFingerprintKeyAndMutatedFormKey() {
        val fp = "ab".repeat(32)
        val persistedHost = SavedVelaHost(
            id = "host-1",
            name = "Studio Mac",
            lanIp = "192.168.1.50",
            remoteIp = "100.64.0.5",
            port = 47890,
            fingerprint = fp,
            hostOs = "macos"
        )
        // User cleared formFingerprint in the edit sheet before tapping "删除此电脑"
        val mutatedFormKey = VelaCredentialVault.resolveHostKey(
            fingerprint = "",
            lanIp = "192.168.1.50",
            remoteIp = "100.64.0.5",
            hostName = "Studio Mac"
        )
        assertEquals("lan:192.168.1.50", mutatedFormKey)

        val keysToClear = resolveVaultKeysForHostDeletion(persistedHost, mutatedFormKey)
        assertTrue("Persisted 64-hex fingerprint vault key must be cleared", fp in keysToClear)
        assertTrue("Current form vault key must also be cleared", mutatedFormKey in keysToClear)
        assertEquals(2, keysToClear.size)
    }

    @Test
    fun tofuVaultMigrationPreservesOldLanIpKeyWhenMtlsVerifiesNewLanIp() {
        val newFp = "cd".repeat(32)
        val oldLanIp = "192.168.1.10"
        val verifiedNewLanIp = extractVerifiedLanIpForPersistence("192.168.1.88:47890", oldLanIp)
        assertEquals("192.168.1.88", verifiedNewLanIp)

        val migration = resolveTofuVaultMigrationKeys(
            previousFingerprint = "",
            previousLanIp = oldLanIp,
            remoteIp = "100.64.0.10",
            hostName = "Studio Mac",
            newFingerprintHex = newFp,
            updatedLanIp = verifiedNewLanIp!!
        )
        assertEquals("lan:192.168.1.10" to newFp, migration)

        // Already-pinned host does not trigger TOFU migration
        val alreadyPinned = resolveTofuVaultMigrationKeys(
            previousFingerprint = newFp,
            previousLanIp = oldLanIp,
            remoteIp = "100.64.0.10",
            hostName = "Studio Mac",
            newFingerprintHex = newFp,
            updatedLanIp = verifiedNewLanIp
        )
        assertEquals(null, alreadyPinned)
    }
}
