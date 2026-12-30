package app.vela.android

import app.vela.android.prefs.DeviceFormFactor
import app.vela.android.prefs.SavedVelaHost
import app.vela.android.prefs.TargetDisplaySpec
import app.vela.android.security.VelaCredentialVault
import app.vela.android.session.ActiveSessionOwnership
import app.vela.android.session.ConnectionLivenessWatchdog
import app.vela.android.session.DesktopStateKind
import app.vela.android.session.DesktopStateV2Payload
import app.vela.android.session.HostDirectEndpointsPayload
import app.vela.android.session.HostSessionSlot
import app.vela.android.session.HostSessionSpec
import app.vela.android.session.HostSessionTransport
import app.vela.android.session.LivenessCheckResult
import app.vela.android.session.MultiHostSessionHub
import app.vela.android.session.NetworkLostAction
import app.vela.android.session.NetworkRoamingAction
import app.vela.android.session.NetworkRoamingPolicy
import app.vela.android.session.PendingIncomingFileOffer
import app.vela.android.session.RelayDirectUpgradePolicy
import app.vela.android.session.SessionNewIntentAction
import app.vela.android.session.VirtualDisplayOrientationSpec
import app.vela.android.session.decideSessionNewIntentAction
import app.vela.android.transport.ConnectionPathKind
import app.vela.android.transport.UsbTransportMode
import app.vela.android.transport.VelaNativeBridge
import app.vela.android.transport.VelaNativeCallback
import app.vela.android.transport.VelaNativeClient
import android.view.Surface
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.file.Files
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

class SessionLifecycleAndSecurityTest {

    internal class CountingBridge(
        private val onConnect: (VelaNativeCallback) -> Unit = {}
    ) : VelaNativeBridge {
        val unlockRequests = AtomicInteger(0)
        val connectCalls = AtomicInteger(0)
        val liveHandles = AtomicInteger(0)
        var handoffAddr: String? = null
        val sasTransitions = mutableListOf<Boolean>()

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
            this.handoffAddr = handoffAddr
            return connect(endpoints, pinnedFingerprint, p2pEndpointId, p2pEnabled, customRelayUrl, callback)
        }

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
            onConnect(callback)
            return 42L
        }

        override fun sendControlJson(handle: Long, jsonBytes: ByteArray): Boolean {
            val control = org.json.JSONTokener(jsonBytes.decodeToString()).nextValue() as? org.json.JSONObject ?: return true
            if (control.has("UnlockSessionRequest")) unlockRequests.incrementAndGet()
            control.optJSONObject("Input")?.optJSONObject("Key")?.let {
                if (it.optInt("mac_keycode") == 117 && it.optInt("modifiers") == 6) {
                    sasTransitions.add(it.getBoolean("down"))
                }
            }
            return true
        }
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
        var attachedCount = 0
        var detachedCount = 0
        override fun attachVideoSurface(surface: String): Boolean {
            attachedCount++
            return true
        }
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
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "ok", currentSurface = "surf-1", connectGeneration = gen1)
        hub.onSlotHelloAcked("mac-1", connectGeneration = gen1)
        assertTrue(slot.surfaceAttached)
        assertEquals(gen1, slot.surfaceAttachedGeneration)

        // Roaming or manual reconnect advances slot to generation 2: the gen-1 surface lease
        // immediately stops reporting as attached for gen-2 even before onSlotDisconnected arrives.
        val gen2 = ++slot.connectGeneration
        assertFalse("Generation 1 callback must be rejected", SlotGenerationGate.isCurrent(slot, gen1))
        assertTrue("Generation 2 callback must be accepted", SlotGenerationGate.isCurrent(slot, gen2))
        assertFalse("Gen-2 must not inherit gen-1 surfaceAttached lease", slot.surfaceAttached)

        // Gen-2 connects and attaches surface under its own generation lease
        assertTrue(hub.onSlotConnected("mac-1", "100.64.0.10:47890", "ok", currentSurface = "surf-1", connectGeneration = gen2))
        assertNotNull(hub.onSlotHelloAcked("mac-1", connectGeneration = gen2))
        assertTrue(slot.surfaceAttached)
        assertEquals(gen2, slot.surfaceAttachedGeneration)

        // Simulate stale gen-1 onError / onDisconnected handler checking SlotGenerationGate & hub gate
        if (SlotGenerationGate.isCurrent(hub.getSlot("mac-1"), gen1)) {
            hub.onSlotDisconnected("mac-1")
        }
        assertNull("Hub must also ignore stale gen-1 disconnect", hub.onSlotDisconnected("mac-1", connectGeneration = gen1))
        assertTrue("Gen-2 slot must remain connected with surface attached", slot.isConnected)
        assertTrue(slot.surfaceAttached)
        assertEquals(gen2, slot.surfaceAttachedGeneration)
        assertEquals(0, transport.detachedCount)
    }

    @Test
    fun biometricCallbackCannotUseStaleLockedUiOnDefaultDesktop() {
        val hub = MultiHostSessionHub<String>(
            isSurfaceValid = { true },
            transportFactory = { NoopTransport() to null }
        )
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "Win", "windows"), makeActive = true)!!
        hub.onSlotConnected(slot.hostId, "direct", "ok")
        hub.onSlotHelloAcked(slot.hostId)
        slot.remoteLocked = true
        slot.protocolExtensionVersion = 2
        slot.supportsDesktopStateV2 = true
        val login = DesktopStateV2Payload(
            sessionId = 2, desktopEpoch = 8, state = DesktopStateKind.LOCKED,
            desktopName = "Winlogon", canCaptureSecureDesktop = true, canSendSas = true
        )
        slot.desktopStateV2 = login
        val prompt = BiometricUnlockGate.PromptTarget(slot)
        val other = hub.openOrGetSlot(HostSessionSpec("other", "Win", "windows"), makeActive = false)!!
        other.desktopStateV2 = login
        assertFalse(prompt.isCurrent(other))
        assertTrue(prompt.isCurrent(hub.activeSlot))
        slot.desktopStateV2 = login.copy(sessionId = 3)
        assertFalse(prompt.isCurrent(hub.activeSlot))
        slot.desktopStateV2 = login.copy(desktopEpoch = 9)
        assertFalse(prompt.isCurrent(hub.activeSlot))
        slot.desktopStateV2 = login
        slot.connectGeneration++
        assertFalse(prompt.isCurrent(hub.activeSlot))
        fun canDeliver() = BiometricUnlockGate.canDeliverUnlockedCredential(
            slot.hostId, slot, hub.activeHostId, hub.getSlot(slot.hostId),
            isRemoteLockedUi = true, intentionalDisconnect = false, isFinishing = false, isDestroyed = false
        )
        assertTrue(canDeliver())
        slot.desktopStateV2 = login.copy(desktopName = "Default")
        val chars = charArrayOf('x')
        assertFalse(BiometricUnlockGate.deliverOrWipe(chars, canDeliver()) { fail("late credential") })
        assertTrue(chars.all { it == '\u0000' })
        slot.desktopStateV2 = null
        assertFalse(canDeliver())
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
        hub.onSlotHelloAcked("host-a")
        hub.onSlotConnected("host-b", "192.168.1.20:47890", "ok")
        hub.onSlotHelloAcked("host-b")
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

    @Test
    fun switchTransitionTrackerFencesIncomingHostGenerationAndIgnoresOutgoingFrames() {
        val tracker = SwitchTransitionTracker()
        tracker.armHostSwitch(targetHostId = "host-b", targetGeneration = 3, armedAtMs = 1_000L)
        assertTrue(tracker.isActive)

        // Late frame from outgoing host-a MUST NOT dismiss transition preview
        assertFalse(
            tracker.onDecodedFrame(
                hostId = "host-a",
                generation = 1,
                gopId = 9,
                frameId = 42,
                width = 1920,
                height = 1080,
                isKeyframe = true,
                isFirstFrame = true,
                nowMs = 1_200L
            )
        )
        assertTrue(tracker.isActive)

        // Stale generation frame from host-b MUST NOT dismiss transition preview
        assertFalse(
            tracker.onDecodedFrame(
                hostId = "host-b",
                generation = 2,
                gopId = 1,
                frameId = 1,
                width = 1920,
                height = 1080,
                isKeyframe = true,
                isFirstFrame = true,
                nowMs = 1_250L
            )
        )
        assertTrue(tracker.isActive)

        // Real decoded frame from incoming (host-b, gen 3) dismisses cleanly
        assertTrue(
            tracker.onDecodedFrame(
                hostId = "host-b",
                generation = 3,
                gopId = 1,
                frameId = 1,
                width = 2560,
                height = 1440,
                isKeyframe = true,
                isFirstFrame = true,
                nowMs = 1_300L
            )
        )
        assertFalse(tracker.isActive)
    }

    @Test
    fun autoWarmupDisplayThumbnailsRestrictedToActiveConnectedSlotsLackingPreviews() {
        val displays = listOf("virtual", "primary")
        // Standby host must NEVER auto-warmup on HostDisplaysUpdate
        assertFalse(
            shouldAutoWarmupDisplayThumbnails(
                isActiveSlot = false,
                isConnected = true,
                supportsV06 = true,
                hostId = "host-b",
                displayIds = displays,
                existingPreviewKeys = emptySet()
            )
        )
        // Active connected v0.6 slot missing previews warms up
        assertTrue(
            shouldAutoWarmupDisplayThumbnails(
                isActiveSlot = true,
                isConnected = true,
                supportsV06 = true,
                hostId = "host-a",
                displayIds = displays,
                existingPreviewKeys = setOf("host:host-a", "display:host-a:virtual")
            )
        )
        // Active slot already having fresh previews for all displays skips routine SetOrientation burst
        assertFalse(
            shouldAutoWarmupDisplayThumbnails(
                isActiveSlot = true,
                isConnected = true,
                supportsV06 = true,
                hostId = "host-a",
                displayIds = displays,
                existingPreviewKeys = setOf("host:host-a", "display:host-a:virtual", "display:host-a:primary")
            )
        )
    }

    @Test
    fun heldHardwareInputTrackerFlushesKeysAndMouseButtonsToOutgoingHostBeforeSwitch() {
        val tracker = HeldHardwareInputTracker()
        // Hold Shift (56), Cmd (55), 'A' (0), and Left+Right mouse buttons on Host A
        tracker.onKeyEvent(56, down = true)
        tracker.onKeyEvent(55, down = true)
        tracker.onKeyEvent(0, down = true)
        tracker.onMouseButtonEvent("Left", down = true, useCurrentPos = false)
        tracker.onMouseButtonEvent("Right", down = true, useCurrentPos = true)
        assertTrue(tracker.hasHeldInputs())

        val outgoingKeyUps = mutableListOf<Int>()
        val outgoingMouseUps = mutableListOf<Pair<String, Boolean>>()
        tracker.flushAll(
            cursorXNorm = 0.5f,
            cursorYNorm = 0.5f,
            sendKeyUp = { code -> outgoingKeyUps.add(code) },
            sendMouseUp = { _, _, btn, useCur -> outgoingMouseUps.add(btn to useCur) }
        )

        // Non-modifier 'A' (0) must release before modifiers Shift (56), Cmd (55)
        assertEquals(listOf(0, 56, 55), outgoingKeyUps)
        assertEquals(listOf("Left" to false, "Right" to true), outgoingMouseUps)
        assertFalse(tracker.hasHeldInputs())
    }

    @Test
    fun micSessionCallbackFenceDropsStaleHostAActiveAndEmitsDeadMicFalseToOriginatingClient() {
        val fence = MicSessionCallbackFence<String>()
        val sentControls = mutableListOf<Pair<String, Boolean>>()
        var uiMicEnabled = false
        var errorToasts = 0

        // Start mic on Host A
        val tokenA = fence.begin(hostId = "host-a", client = "client-a")
        // User switches to Host B before Host A's delayed onStateChanged(true) arrives -> fence invalidates tokenA!
        fence.invalidate()

        var activeHost = "host-b"
        val connectedHosts = mutableSetOf("host-a", "host-b")

        // Delayed onStateChanged(true) from Host A's stopped capture MUST be dropped (never reaches Host B!)
        fence.handleStateChanged(
            token = tokenA,
            active = true,
            errorMessage = null,
            isHostActive = { it == activeHost },
            isHostConnected = { it in connectedHosts },
            onUpdateUiMicEnabled = { uiMicEnabled = it },
            onSendMicControl = { c, enabled -> sentControls.add(c to enabled) },
            onShowActiveBadge = {},
            onShowErrorToast = { errorToasts++ }
        )
        assertFalse(uiMicEnabled)
        assertTrue("Stale Host A active callback must NEVER send AudioMicControl(true) to Host B", sentControls.isEmpty())

        // Start mic on Host B, then simulate read < 0 dead-mic error -> MUST emit AudioMicControl(false) to client-b!
        val tokenB = fence.begin(hostId = "host-b", client = "client-b")
        fence.handleStateChanged(
            token = tokenB,
            active = true,
            errorMessage = null,
            isHostActive = { it == activeHost },
            isHostConnected = { it in connectedHosts },
            onUpdateUiMicEnabled = { uiMicEnabled = it },
            onSendMicControl = { c, enabled -> sentControls.add(c to enabled) },
            onShowActiveBadge = {},
            onShowErrorToast = { errorToasts++ }
        )
        assertTrue(uiMicEnabled)
        assertEquals(listOf("client-b" to true), sentControls)

        fence.handleStateChanged(
            token = tokenB,
            active = false,
            errorMessage = "麦克风设备已断开或不可用",
            isHostActive = { it == activeHost },
            isHostConnected = { it in connectedHosts },
            onUpdateUiMicEnabled = { uiMicEnabled = it },
            onSendMicControl = { c, enabled -> sentControls.add(c to enabled) },
            onShowActiveBadge = {},
            onShowErrorToast = { errorToasts++ }
        )
        assertFalse(uiMicEnabled)
        assertEquals(listOf("client-b" to true, "client-b" to false), sentControls)
        assertEquals(1, errorToasts)
    }

    @Test
    fun multiHostFileTransferEnforces512MiBCapHandlesStandbyAndIntermediateProgressAndExportFallback() {
        // 1. copyAndHashWithCap aborts immediately when stream exceeds cap without copying excess bytes
        val cappedOut = ByteArrayOutputStream()
        try {
            copyAndHashWithCap(
                input = ByteArrayInputStream(ByteArray(1025) { 0x2A }),
                output = cappedOut,
                maxBytes = 1024L
            )
            fail("Expected FileSizeLimitExceededException for stream > maxBytes")
        } catch (_: FileSizeLimitExceededException) {
            assertTrue("Overflow chunk must not be written past cap", cappedOut.size() <= 1024)
        }

        // Exact-size stream succeeds
        val okOut = ByteArrayOutputStream()
        val (writtenBytes, sha) = copyAndHashWithCap(
            input = ByteArrayInputStream(ByteArray(512) { 0x07 }),
            output = okOut,
            maxBytes = 512L
        )
        assertEquals(512L, writtenBytes)
        assertEquals(64, sha.length)

        // 2. Multi-host registry keys by (hostId, transferId), handles standby FileProgress/FileResponse/disconnect
        val tempDir = Files.createTempDirectory("vela_r2_file_test").toFile()
        try {
            val registry = MultiHostFileTransferRegistry()
            val tmpA = File(tempDir, "hostA_1.bin").apply { writeText("payload-a") }
            val tmpB = File(tempDir, "hostB_1.bin").apply { writeText("payload-b") }
            // Same transferId = 1L on two different hosts must NOT collide!
            registry.registerOutgoing(PendingOutgoingFile("host-a", 1L, "a.bin", tmpA, 1000L))
            registry.registerOutgoing(PendingOutgoingFile("host-b", 1L, "b.bin", tmpB, 2000L))

            assertTrue(registry.onFileProgress("host-b", 1L, 2000, 2000, true, "") is FileProgressOutcome.NoOp)
            registry.putAcceptedIncoming("host-a", PendingIncomingFileOffer(9L, "in.pdf", 123L))
            assertTrue(registry.onFileProgress("host-a", 9L, 123, 123, true, "") is FileProgressOutcome.NoOp)
            assertNotNull(registry.removeAcceptedIncoming("host-a", 9L))
            registry.getOutgoing("host-a", 1L)!!.accepted = true
            // Cross-cutting WS1 contract: intermediate FileProgress(done=false, bytesDone>0) updates banner ONLY,
            // never removes pendingOutgoing or deletes tempFile!
            val midOutcome = registry.onFileProgress(
                hostId = "host-a",
                transferId = 1L,
                bytesDone = 500L,
                totalBytes = 1000L,
                done = false,
                error = ""
            )
            assertTrue(midOutcome is FileProgressOutcome.InProgress)
            assertTrue((midOutcome as FileProgressOutcome.InProgress).banner.contains("50%"))
            assertNotNull("Intermediate done=false must keep pendingOutgoing", registry.getOutgoing("host-a", 1L))
            assertTrue("Intermediate done=false must keep tempFile", tmpA.exists())

            val staged = registry.onFileProgress("host-a", 1L, 1000, 1000, false, "")
            assertTrue((staged as FileProgressOutcome.InProgress).banner.contains("未确认"))
            assertNotNull(registry.getOutgoing("host-a", 1L))
            // Completion on host-a (even while in standby!) deletes tmpA cleanly without touching host-b
            val doneOutcome = registry.onFileProgress(
                hostId = "host-a",
                transferId = 1L,
                bytesDone = 1000L,
                totalBytes = 1000L,
                done = true,
                error = ""
            )
            assertTrue(doneOutcome is FileProgressOutcome.Completed)
            assertEquals("a.bin", (doneOutcome as FileProgressOutcome.Completed).outgoing?.filename)
            assertNull(registry.getOutgoing("host-a", 1L))
            assertFalse("Completed outgoing tempFile must be deleted", tmpA.exists())
            assertNotNull("Host B transfer #1 must remain intact", registry.getOutgoing("host-b", 1L))
            assertTrue(tmpB.exists())

            // Disconnect on host-b cleans up its pending outgoing tempFile + pending offer cleanly
            registry.setPendingIncomingOffer("host-b", PendingIncomingFileOffer(9L, "in.pdf", 123L))
            assertTrue(registry.cleanupHost("host-b"))
            assertTrue(registry.onFileProgress("host-b", 1L, 2000, 2000, true, "") is FileProgressOutcome.NoOp)
            assertNull(registry.getOutgoing("host-b", 1L))
            assertNull(registry.getPendingIncomingOffer("host-b"))
            assertFalse("Disconnected host tempFile must be deleted", tmpB.exists())

            // 3. Failed MediaStore export surfaces real fallback path instead of misleading Downloads/Vela
            val okToast = formatReceivedFileToast("doc.pdf", 2048L, exportedToPublicDownloads = true, fallbackPath = "/app/files/doc.pdf")
            assertTrue(okToast.contains("Downloads/Vela"))
            val fallbackToast = formatReceivedFileToast("doc.pdf", 2048L, exportedToPublicDownloads = false, fallbackPath = "/app/files/doc.pdf")
            assertFalse("Failed MediaStore export must not claim Downloads/Vela", fallbackToast.contains("Downloads/Vela"))
            assertTrue("Failed MediaStore export must surface real fallback path", fallbackToast.contains("/app/files/doc.pdf"))
        } finally {
            tempDir.deleteRecursively()
        }
    }

    @Test
    fun sessionFileConsentDoesNotAuthorizeAnotherHostOrReconnect() {
        val registry = MultiHostFileTransferRegistry()
        assertFalse(registry.shouldAutoAccept("host-a", 4, globallyEnabled = false))
        registry.allowSessionAutoAccept("host-a", 4)
        assertTrue(registry.shouldAutoAccept("host-a", 4, globallyEnabled = false))
        assertFalse("A standby host has no session consent", registry.shouldAutoAccept("host-b", 4, globallyEnabled = false))
        assertFalse("A new connection has no session consent", registry.shouldAutoAccept("host-a", 5, globallyEnabled = false))
        assertTrue(registry.shouldAutoAccept("host-b", 4, globallyEnabled = true))
        registry.cleanupHost("host-a")
        assertFalse(registry.shouldAutoAccept("host-a", 4, globallyEnabled = false))
    }

    @Test
    fun staleFileDialogCannotClaimAReplacementOrAnotherHostOffer() {
        val registry = MultiHostFileTransferRegistry()
        val shown = PendingIncomingFileOffer(9L, "example.dat", 3L)
        val replacement = shown.copy()
        registry.setPendingIncomingOffer("host-a", shown)
        registry.setPendingIncomingOffer("host-b", shown.copy())
        assertFalse(registry.claimPendingIncomingOffer("host-b", shown))
        registry.setPendingIncomingOffer("host-a", replacement)
        assertFalse(registry.claimPendingIncomingOffer("host-a", shown))
        assertTrue(registry.claimPendingIncomingOffer("host-a", replacement))
        assertFalse(registry.claimPendingIncomingOffer("host-a", replacement))
        assertNotNull(registry.getPendingIncomingOffer("host-b"))
    }

    @Test
    fun helloAckSyncsAutoColorRefreshPlacementAndPreservesOrientationLockedOnReconnect() {
        val sentQuality = mutableListOf<String>()
        val sentRefresh = mutableListOf<Int>()
        val sentPlacement = mutableListOf<String>()

        syncPreferencesAfterHelloAck(
            colorMode = "auto",
            targetRefreshHz = 120,
            displayPlacement = "left",
            sendVideoQuality = { sentQuality.add(it); true },
            sendRefreshRate = { sentRefresh.add(it); true },
            sendDisplayPlacement = { sentPlacement.add(it); true }
        )
        assertEquals("HelloAck must explicitly sync videoColorMode(\"auto\")", listOf("auto"), sentQuality)
        assertEquals("HelloAck must explicitly sync preferredRefreshHz", listOf(120), sentRefresh)
        assertEquals("HelloAck must explicitly sync displayPlacement", listOf("left"), sentPlacement)

        // Orientation lock preserves locked landscape spec even if phone rotated to portrait before reconnect
        val portraitDevice = TargetDisplaySpec(
            pixelWidth = 1260,
            pixelHeight = 2800,
            scale = 3,
            isPortrait = true,
            formFactor = DeviceFormFactor.PHONE
        )
        val lastLandscape = VirtualDisplayOrientationSpec(
            isPortrait = false,
            pixelWidth = 2800,
            pixelHeight = 1260,
            scale = 3
        )
        val resolvedLocked = resolveConnectDisplaySpec(
            deviceSpec = portraitDevice,
            orientationLocked = true,
            lockedIsPortrait = false,
            lastSyncedVirtualSpec = lastLandscape
        )
        assertFalse("Locked landscape orientation must survive reconnect", resolvedLocked.isPortrait)
        assertEquals(2800, resolvedLocked.pixelWidth)
        assertEquals(1260, resolvedLocked.pixelHeight)

        // Unlocked orientation follows live device orientation
        val resolvedUnlocked = resolveConnectDisplaySpec(
            deviceSpec = portraitDevice,
            orientationLocked = false,
            lockedIsPortrait = false,
            lastSyncedVirtualSpec = lastLandscape
        )
        assertTrue(resolvedUnlocked.isPortrait)
        assertEquals(1260, resolvedUnlocked.pixelWidth)
        assertEquals(2800, resolvedUnlocked.pixelHeight)
    }

    @Test
    fun claimingSecondSessionInstanceImmediatelySupersedesFirstAndSerializesTeardownBeforeDial() {
        val ownership = ActiveSessionOwnership()
        val teardownExecutor = Executors.newSingleThreadExecutor()
        val bridge = CountingBridge()
        val firstClient = VelaNativeClient(bridge)
        val secondClient = VelaNativeClient(bridge)
        val firstSuperseded = AtomicBoolean(false)
        val firstTeardownCompleted = AtomicBoolean(false)
        val secondDialSawFirstClosed = AtomicBoolean(false)

        try {
            // Instance #1 claims ownership and opens a native connection
            val token1 = ownership.claim {
                firstSuperseded.set(true)
                firstClient.markPermanentlyClosed()
                teardownExecutor.execute {
                    Thread.sleep(40L)
                    firstClient.disconnect()
                    firstTeardownCompleted.set(true)
                }
            }
            assertTrue(ownership.isOwner(token1))
            val ok1 = firstClient.connectEx(
                endpoints = listOf("192.168.1.250:47890"),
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
            assertTrue(ok1)
            assertEquals(1, bridge.liveHandles.get())

            // Instance #2 claims ownership while Instance #1 is still alive in the back stack
            val token2 = ownership.claim {}
            assertTrue("Instance #1 must be synchronously superseded", firstSuperseded.get())
            assertFalse("Instance #1 must immediately lose ownership", ownership.isOwner(token1))
            assertTrue("Instance #2 must hold ownership", ownership.isOwner(token2))
            assertTrue("Instance #1 client must be permanently closed immediately", firstClient.isPermanentlyClosed)

            // Instance #2 dials through SessionConnectGate: MUST wait for Instance #1's teardown
            val canDial2 = SessionConnectGate.awaitTeardownAndShouldDial(
                teardownExecutor = teardownExecutor,
                timeoutMs = 1500L
            ) {
                ownership.isOwner(token2) && !secondClient.isPermanentlyClosed
            }
            assertTrue(canDial2)
            assertTrue("Instance #1 teardown must complete before Instance #2 dials", firstTeardownCompleted.get())
            secondDialSawFirstClosed.set(bridge.liveHandles.get() == 0)
            assertTrue("Instance #1 native handle must be closed before Instance #2 dials", secondDialSawFirstClosed.get())

            // Delayed onDestroy() of superseded Instance #1 must NOT release Instance #2's ownership or stop FGS
            assertFalse(
                "Delayed onDestroy() of superseded instance must not release active owner",
                ownership.releaseIfOwner(token1)
            )
            assertTrue(ownership.isOwner(token2))

            // Active Instance #2 onDestroy() releases cleanly
            assertTrue(ownership.releaseIfOwner(token2))
            assertFalse(ownership.isOwner(token2))
        } finally {
            teardownExecutor.shutdownNow()
        }
    }

    @Test
    fun sessionNewIntentDecisionCoversResumeKeepReconnectSwitchAndOpen() {
        assertEquals(
            SessionNewIntentAction.IGNORE_RESUME_ONLY,
            decideSessionNewIntentAction(
                hasExplicitTarget = false,
                targetHostId = "",
                activeHostId = "mac-1",
                activeIsLiveOrConnecting = true,
                hasExistingSlot = true
            )
        )
        assertEquals(
            SessionNewIntentAction.KEEP_ACTIVE_HOST,
            decideSessionNewIntentAction(
                hasExplicitTarget = true,
                targetHostId = "mac-1",
                activeHostId = "mac-1",
                activeIsLiveOrConnecting = true,
                hasExistingSlot = true
            )
        )
        assertEquals(
            SessionNewIntentAction.RECONNECT_ACTIVE_HOST,
            decideSessionNewIntentAction(
                hasExplicitTarget = true,
                targetHostId = "mac-1",
                activeHostId = "mac-1",
                activeIsLiveOrConnecting = false,
                hasExistingSlot = true
            )
        )
        assertEquals(
            SessionNewIntentAction.SWITCH_EXISTING_SLOT,
            decideSessionNewIntentAction(
                hasExplicitTarget = true,
                targetHostId = "win-2",
                activeHostId = "mac-1",
                activeIsLiveOrConnecting = true,
                hasExistingSlot = true
            )
        )
        assertEquals(
            SessionNewIntentAction.OPEN_ADDITIONAL_SLOT,
            decideSessionNewIntentAction(
                hasExplicitTarget = true,
                targetHostId = "win-3",
                activeHostId = "mac-1",
                activeIsLiveOrConnecting = true,
                hasExistingSlot = false
            )
        )
    }

    @Test
    fun networkRoamingPolicyForcesReconnectOnLanToCellUpgradesOnCellToWifiAndGuardsUsb() {
        // Wi-Fi LAN_DIRECT -> Cellular MUST reconnect immediately (NEVER lie "rebind succeeded" on 192.168.x.x)
        assertEquals(
            NetworkRoamingAction.RECONNECT_IMMEDIATELY,
            NetworkRoamingPolicy.decideRoamingAction(
                currentPathKind = ConnectionPathKind.LAN_DIRECT,
                isNewWifi = false,
                isNewCellular = true,
                hasLanIpCandidate = true
            )
        )
        // Cellular Tailscale/P2P -> Home Wi-Fi with saved LAN IP upgrades cleanly back to raw LAN
        assertEquals(
            NetworkRoamingAction.UPGRADE_TO_LAN_RECONNECT,
            NetworkRoamingPolicy.decideRoamingAction(
                currentPathKind = ConnectionPathKind.TAILSCALE_DIRECT,
                isNewWifi = true,
                isNewCellular = false,
                hasLanIpCandidate = true
            )
        )
        assertEquals(
            NetworkRoamingAction.UPGRADE_TO_LAN_RECONNECT,
            NetworkRoamingPolicy.decideRoamingAction(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                isNewWifi = true,
                isNewCellular = false,
                hasLanIpCandidate = true
            )
        )
        // Tailscale/P2P on Cellular roam verifies liveness via real Pong before claiming smooth migration
        assertEquals(
            NetworkRoamingAction.REBIND_AND_VERIFY_PONG,
            NetworkRoamingPolicy.decideRoamingAction(
                currentPathKind = ConnectionPathKind.TAILSCALE_DIRECT,
                isNewWifi = false,
                isNewCellular = true,
                hasLanIpCandidate = true
            )
        )
        // USB wired bridge is untouched by Wi-Fi/Cellular switches or drops
        assertEquals(
            NetworkRoamingAction.KEEP_USB_NO_OP,
            NetworkRoamingPolicy.decideRoamingAction(
                currentPathKind = ConnectionPathKind.USB_WIRED,
                isNewWifi = false,
                isNewCellular = true,
                hasLanIpCandidate = true
            )
        )
        assertEquals(
            NetworkLostAction.KEEP_USB_NO_OP,
            NetworkRoamingPolicy.decideNetworkLostAction(
                currentPathKind = ConnectionPathKind.USB_WIRED,
                hasRemainingDefaultNetwork = false
            )
        )
        assertEquals(
            NetworkLostAction.LAN_WIFI_LOST_IMMEDIATE_NOTICE,
            NetworkRoamingPolicy.decideNetworkLostAction(
                currentPathKind = ConnectionPathKind.LAN_DIRECT,
                hasRemainingDefaultNetwork = false
            )
        )
    }

    @Test
    fun heartbeatLivenessWatchdogWarnsAt4500msAndTriggersDeadReconnectAt7500ms() {
        val base = 10_000L
        assertEquals(
            LivenessCheckResult.HEALTHY,
            ConnectionLivenessWatchdog.evaluate(base + 3_000L, base, isConnected = true, isForeground = true)
        )
        assertEquals(
            LivenessCheckResult.WARN_PROBING,
            ConnectionLivenessWatchdog.evaluate(base + 5_000L, base, isConnected = true, isForeground = true)
        )
        assertEquals(
            LivenessCheckResult.DEAD_RECONNECT,
            ConnectionLivenessWatchdog.evaluate(base + 9_500L, base, isConnected = true, isForeground = true)
        )
        // High-RTT WAN / DERP scales thresholds adaptively instead of killing jittery links at 9.5s
        assertEquals(
            LivenessCheckResult.WARN_PROBING,
            ConnectionLivenessWatchdog.evaluate(base + 9_500L, base, isConnected = true, isForeground = true, rttMs = 1_500f)
        )
        assertEquals(
            LivenessCheckResult.DEAD_RECONNECT,
            ConnectionLivenessWatchdog.evaluate(base + 12_000L, base, isConnected = true, isForeground = true, rttMs = 1_500f)
        )
        // Backgrounded or already disconnected sessions never fire spurious foreground watchdog reconnects
        assertEquals(
            LivenessCheckResult.HEALTHY,
            ConnectionLivenessWatchdog.evaluate(base + 20_000L, base, isConnected = true, isForeground = false)
        )
        assertEquals(
            LivenessCheckResult.HEALTHY,
            ConnectionLivenessWatchdog.evaluate(base + 20_000L, base, isConnected = false, isForeground = true)
        )
    }

    @Test
    fun roamingDirectReconnectResetsDecodeRouteAndReattachesNdkSurfaceToNewHandle() {
        val route = app.vela.android.video.VideoDecodeRouteState<String>()
        val surface = "SurfaceView#1"
        var attachCount = 0

        // 1. Initial Wi-Fi LAN connection attaches NDK surface once.
        assertTrue(route.onSurfaceAvailable(surface, tryAttachNdk = true) {
            attachCount += 1
            true
        })
        assertTrue(route.ndkActive)
        assertEquals(1, attachCount)

        // 2. Wi-Fi -> 5G roaming calls initiateConnectForSlot directly without waiting for old
        //    onDisconnected: resetting route MUST clear ndkActive while keeping activeSurface
        //    ready so the newly connected 5G native handle actually receives attachNdk(surface).
        assertTrue(route.onDisconnected())
        assertFalse(route.ndkActive)
        assertEquals(surface, route.activeSurface)

        assertTrue(route.onSurfaceAvailable(surface, tryAttachNdk = true) {
            attachCount += 1
            true
        })
        assertTrue(route.ndkActive)
        assertEquals(2, attachCount)
    }

    @Test
    fun generationLeaseNeverShortCircuitsAcrossGenerationBumpOrHostSwitchWithoutOnDisconnected() {
        val route = app.vela.android.video.VideoDecodeRouteState<String>()
        val surface = "SurfaceView#1"
        var attachCount = 0

        // 1. Bind NDK to (mac-1, gen=1) on SurfaceView#1
        assertTrue(
            route.onSurfaceAvailable(
                surface = surface,
                tryAttachNdk = true,
                hostId = "mac-1",
                generation = 1
            ) {
                attachCount += 1
                true
            }
        )
        assertTrue(route.ndkActive)
        assertEquals("mac-1", route.boundHostId)
        assertEquals(1, route.boundGeneration)
        assertTrue(route.isBoundTo(surface, "mac-1", 1))
        assertEquals(1, attachCount)

        // 2. Repeated surfaceChanged for the EXACT same (surface, hostId, generation) short-circuits
        assertTrue(
            route.onSurfaceAvailable(
                surface = surface,
                tryAttachNdk = true,
                hostId = "mac-1",
                generation = 1
            ) {
                attachCount += 1
                true
            }
        )
        assertEquals("Same lease must short-circuit without redundant attach", 1, attachCount)

        // 3. Direct roaming reconnect advances gen=1 -> gen=2 WITHOUT calling onDisconnected():
        //    onSurfaceAvailable MUST re-bind unconditionally instead of short-circuiting on stale gen=1!
        assertFalse(route.isBoundTo(surface, "mac-1", 2))
        assertTrue(
            route.onSurfaceAvailable(
                surface = surface,
                tryAttachNdk = true,
                hostId = "mac-1",
                generation = 2
            ) {
                attachCount += 1
                true
            }
        )
        assertEquals("New generation without onDisconnected MUST invoke attachNdk", 2, attachCount)
        assertEquals("mac-1", route.boundHostId)
        assertEquals(2, route.boundGeneration)
        assertTrue(route.isBoundTo(surface, "mac-1", 2))

        // 4. Host switch mac-1 -> win-2 on the EXACT same surface & generation=2 WITHOUT onDisconnected():
        //    onSurfaceAvailable MUST re-bind unconditionally for the new host!
        assertFalse(route.isBoundTo(surface, "win-2", 2))
        assertTrue(
            route.onSurfaceAvailable(
                surface = surface,
                tryAttachNdk = true,
                hostId = "win-2",
                generation = 2
            ) {
                attachCount += 1
                true
            }
        )
        assertEquals("Host switch without onDisconnected MUST invoke attachNdk", 3, attachCount)
        assertEquals("win-2", route.boundHostId)
        assertEquals(2, route.boundGeneration)

        // 5. withHostSwitchTransition binds incoming (hostId, generation) atomically
        val switchedLabel = route.withHostSwitchTransition(
            surface = surface,
            isSurfaceValid = { true },
            resolveBinding = { "mac-1" to 3 }
        ) {
            "switched-to-mac-gen3" to true
        }
        assertEquals("switched-to-mac-gen3", switchedLabel)
        assertTrue(route.isBoundTo(surface, "mac-1", 3))
        assertTrue(
            route.onSurfaceAvailable(
                surface = surface,
                tryAttachNdk = true,
                hostId = "mac-1",
                generation = 3
            ) {
                attachCount += 1
                true
            }
        )
        assertEquals("Post-switch exact lease short-circuits cleanly", 3, attachCount)

        // 6. Failed attach clears ndkActive and lease metadata cleanly
        assertFalse(
            route.onSurfaceAvailable(
                surface = surface,
                tryAttachNdk = true,
                hostId = "mac-1",
                generation = 4
            ) {
                attachCount += 1
                false
            }
        )
        assertEquals(4, attachCount)
        assertFalse(route.ndkActive)
        assertNull(route.boundHostId)
        assertNull(route.boundGeneration)
    }

    @Test
    fun hubDerivedSurfaceAttachedInvalidatesOnGenerationBumpAndStillDetachesStaleLease() {
        val transport = NoopTransport()
        val hub = MultiHostSessionHub<String>(
            isSurfaceValid = { true },
            transportFactory = { transport to null }
        )
        val slot = hub.openOrGetSlot(HostSessionSpec("mac-1", "Mac", "macos"), makeActive = true)!!
        val gen1 = ++slot.connectGeneration
        assertTrue(hub.onSlotConnected("mac-1", "192.168.1.10:47890", "ok", currentSurface = "surf-1", connectGeneration = gen1))
        assertNotNull(hub.onSlotHelloAcked("mac-1", connectGeneration = gen1))
        assertEquals(1, transport.attachedCount)
        assertTrue(slot.surfaceAttached)
        assertEquals(gen1, slot.surfaceAttachedGeneration)

        // Direct roaming reconnect bumps connectGeneration without calling onSlotDisconnected:
        // derived surfaceAttached becomes false immediately, while detachAllSurfaces STILL detaches gen-1!
        val gen2 = ++slot.connectGeneration
        assertFalse("Derived surfaceAttached must become false on generation bump", slot.surfaceAttached)
        assertEquals(gen1, slot.surfaceAttachedGeneration)
        hub.detachAllSurfaces()
        assertEquals("Stale gen-1 native surface must still be detached", 1, transport.detachedCount)
        assertNull(slot.surfaceAttachedGeneration)

        // Gen-2 connects (without surface pre-attach), then HelloAck attaches surface for gen-2
        assertFalse(hub.onSlotConnected("mac-1", "100.64.0.10:47890", "ok", currentSurface = null, attachSurfaceIfActive = false, connectGeneration = gen2))
        assertFalse(slot.surfaceAttached)
        val ack2 = hub.onSlotHelloAcked("mac-1", connectGeneration = gen2, currentSurface = "surf-1", attachSurfaceIfActive = true)
        assertNotNull(ack2)
        assertTrue(ack2!!.attachedNdkSurface)
        assertTrue(slot.surfaceAttached)
        assertEquals(gen2, slot.surfaceAttachedGeneration)
        assertEquals(2, transport.attachedCount)
    }

    @Test
    fun hostSessionSpecOrdersCandidatesLanIpv4ThenTailscaleThenBracketedGlobalIpv6() {
        val spec = HostSessionSpec(
            hostId = "mac-v6",
            hostName = "M4 Mac",
            lanIp = "192.168.1.86",
            ephemeralLanHints = listOf("192.168.1.99"),
            globalIpv6s = listOf("240e:390:1234::1", "2409:8a1e::2"),
            remoteIp = "100.97.36.39",
            port = 47890
        )
        assertEquals(
            listOf(
                "192.168.1.86:47890",
                "192.168.1.99:47890",
                "100.97.36.39:47890",
                "[240e:390:1234::1]:47890",
                "[2409:8a1e::2]:47890"
            ),
            spec.connectEndpoints
        )
        assertTrue(spec.hasDirectWanCandidate)
        assertEquals("240e:390:1234::1", spec.ipv6Ip)
    }

    @Test
    fun parsesHostDirectEndpointsInBothSerdeTaggedAndFlatFormatsAndSanitizesIpv6() {
        val serdeTagged = org.json.JSONObject(
            """{"HostDirectEndpoints":{"lan_ipv4":"192.168.1.86","tailscale_ip":"100.97.36.39","global_ipv6s":["240e:390:1234::1","fe80::1","::1","fd00::1"],"port":47890}}"""
        )
        val parsedTagged = HostDirectEndpointsPayload.parse(serdeTagged)
        assertNotNull(parsedTagged)
        assertEquals("192.168.1.86", parsedTagged!!.lanIpv4)
        assertEquals("100.97.36.39", parsedTagged.tailscaleIp)
        assertEquals(listOf("240e:390:1234::1"), parsedTagged.globalIpv6s)
        assertEquals(47890, parsedTagged.port)

        val flat = org.json.JSONObject(
            """{"type":"host_direct_endpoints","lan_ipv4":"10.0.0.5","tailscale_ip":"","global_ipv6s":["2409:8a1e::42"],"port":47900}"""
        )
        val parsedFlat = HostDirectEndpointsPayload.parse(flat)
        assertNotNull(parsedFlat)
        assertEquals("10.0.0.5", parsedFlat!!.lanIpv4)
        assertEquals("", parsedFlat.tailscaleIp)
        assertEquals(listOf("2409:8a1e::42"), parsedFlat.globalIpv6s)
        assertEquals(47900, parsedFlat.port)

        assertNull(HostDirectEndpointsPayload.parse(org.json.JSONObject("""{"Pong":{"ts_us":1}}""")))
    }

    @Test
    fun roamingAndRelayDirectUpgradePoliciesEnforceVpnTogglePromotionCooldownAndSingleAttemptPerEpoch() {
        // Turning off FlClash VPN on 5G while on P2P_RELAY with global IPv6 upgrades to direct!
        assertEquals(
            NetworkRoamingAction.UPGRADE_TO_DIRECT_RECONNECT,
            NetworkRoamingPolicy.decideRoamingAction(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                isNewWifi = false,
                isNewCellular = true,
                hasLanIpCandidate = true,
                hasDirectWanCandidate = true,
                vpnToggled = true
            )
        )
        // Without any direct WAN candidate, VPN toggle probes Pong safely instead of blind reconnect
        assertEquals(
            NetworkRoamingAction.REBIND_AND_VERIFY_PONG,
            NetworkRoamingPolicy.decideRoamingAction(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                isNewWifi = false,
                isNewCellular = true,
                hasLanIpCandidate = true,
                hasDirectWanCandidate = false,
                vpnToggled = true
            )
        )

        val connectedAt = 10_000L
        // Before 10s cooldown -> blocked
        assertFalse(
            RelayDirectUpgradePolicy.shouldAttemptUpgrade(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                measuredRttMs = 325f,
                hasLocallyReachableDirectCandidate = true,
                isConnected = true,
                isForeground = true,
                isRemoteLocked = false,
                nowMs = connectedAt + 5_000L,
                connectedAtMs = connectedAt,
                lastUpgradeAttemptAtMs = 0L,
                currentNetworkEpoch = 1L,
                lastAttemptedNetworkEpoch = -1L
            )
        )
        // Low-RTT relay (<150ms) -> blocked
        assertFalse(
            RelayDirectUpgradePolicy.shouldAttemptUpgrade(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                measuredRttMs = 80f,
                hasLocallyReachableDirectCandidate = true,
                isConnected = true,
                isForeground = true,
                isRemoteLocked = false,
                nowMs = connectedAt + 12_000L,
                connectedAtMs = connectedAt,
                lastUpgradeAttemptAtMs = 0L,
                currentNetworkEpoch = 1L,
                lastAttemptedNetworkEpoch = -1L
            )
        )
        // No locally reachable direct route (e.g. FlClash still blocking IPv6) -> blocked (zero video disruption!)
        assertFalse(
            RelayDirectUpgradePolicy.shouldAttemptUpgrade(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                measuredRttMs = 325f,
                hasLocallyReachableDirectCandidate = false,
                isConnected = true,
                isForeground = true,
                isRemoteLocked = false,
                nowMs = connectedAt + 12_000L,
                connectedAtMs = connectedAt,
                lastUpgradeAttemptAtMs = 0L,
                currentNetworkEpoch = 1L,
                lastAttemptedNetworkEpoch = -1L
            )
        )
        // High-RTT relay (>=150ms), >=10s cooldown, locally reachable direct route, fresh epoch -> ALLOWED!
        assertTrue(
            RelayDirectUpgradePolicy.shouldAttemptUpgrade(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                measuredRttMs = 325f,
                hasLocallyReachableDirectCandidate = true,
                isConnected = true,
                isForeground = true,
                isRemoteLocked = false,
                nowMs = connectedAt + 12_000L,
                connectedAtMs = connectedAt,
                lastUpgradeAttemptAtMs = 0L,
                currentNetworkEpoch = 1L,
                lastAttemptedNetworkEpoch = -1L
            )
        )
        // Same network epoch already attempted -> BLOCKED forever in this epoch (zero connect storms!)
        assertFalse(
            RelayDirectUpgradePolicy.shouldAttemptUpgrade(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                measuredRttMs = 325f,
                hasLocallyReachableDirectCandidate = true,
                isConnected = true,
                isForeground = true,
                isRemoteLocked = false,
                nowMs = connectedAt + 60_000L,
                connectedAtMs = connectedAt,
                lastUpgradeAttemptAtMs = connectedAt + 12_000L,
                currentNetworkEpoch = 1L,
                lastAttemptedNetworkEpoch = 1L
            )
        )
        // Next network epoch + cooldown elapsed -> ALLOWED again!
        assertTrue(
            RelayDirectUpgradePolicy.shouldAttemptUpgrade(
                currentPathKind = ConnectionPathKind.P2P_RELAY,
                measuredRttMs = 325f,
                hasLocallyReachableDirectCandidate = true,
                isConnected = true,
                isForeground = true,
                isRemoteLocked = false,
                nowMs = connectedAt + 25_000L,
                connectedAtMs = connectedAt,
                lastUpgradeAttemptAtMs = connectedAt + 12_000L,
                currentNetworkEpoch = 2L,
                lastAttemptedNetworkEpoch = 1L
            )
        )

        // Official Tailscale app (`100.64.0.0/10` OS interface present) -> reachable.
        assertTrue(
            RelayDirectUpgradePolicy.isTailscaleCandidateLocallyReachable(
                localTailscaleIpv4Present = true,
                activeVpnPresent = false,
                socketRoutableOverVpn = false
            )
        )
        // FlClash 0.9.6+ Concord `mesh.tailscale`: no `100.x` OS iface, but active VPN + routable socket -> reachable.
        assertTrue(
            RelayDirectUpgradePolicy.isTailscaleCandidateLocallyReachable(
                localTailscaleIpv4Present = false,
                activeVpnPresent = true,
                socketRoutableOverVpn = true
            )
        )
        // No Tailscale interface and no VPN (or unroutable) -> NOT reachable.
        assertFalse(
            RelayDirectUpgradePolicy.isTailscaleCandidateLocallyReachable(
                localTailscaleIpv4Present = false,
                activeVpnPresent = false,
                socketRoutableOverVpn = true
            )
        )
        assertFalse(
            RelayDirectUpgradePolicy.isTailscaleCandidateLocallyReachable(
                localTailscaleIpv4Present = false,
                activeVpnPresent = true,
                socketRoutableOverVpn = false
            )
        )

        // Same-interface CGNAT port churn detection vs real interface / VPN switch.
        assertTrue(
            NetworkRoamingPolicy.isSameInterfaceRebind(
                previousNetworkHandle = 42L,
                newNetworkHandle = 42L,
                transportChanged = false,
                vpnToggled = false
            )
        )
        assertFalse(
            NetworkRoamingPolicy.isSameInterfaceRebind(
                previousNetworkHandle = 42L,
                newNetworkHandle = 99L,
                transportChanged = false,
                vpnToggled = false
            )
        )
        assertFalse(
            NetworkRoamingPolicy.isSameInterfaceRebind(
                previousNetworkHandle = 42L,
                newNetworkHandle = 42L,
                transportChanged = true,
                vpnToggled = false
            )
        )
        assertFalse(
            NetworkRoamingPolicy.isSameInterfaceRebind(
                previousNetworkHandle = 42L,
                newNetworkHandle = 42L,
                transportChanged = false,
                vpnToggled = true
            )
        )
    }

    @Test
    fun backgroundReconnectNeverSyncsGamepadsOrArmsUltraLowLatency() {
        assertFalse(
            "background reconnect must never sync ViGEmBus gamepads to host",
            shouldSyncGamepadsToHost(isForeground = false)
        )
        assertTrue(
            "foreground resume must sync active gamepads to host",
            shouldSyncGamepadsToHost(isForeground = true)
        )
        assertFalse(
            "background state must never arm ull=true even with virtual/hardware gamepad active",
            shouldEnableVideoUltraLowLatency(
                isForeground = false,
                gamepadActive = true,
                relativeMouseForced = true
            )
        )
        assertTrue(
            "foreground gamepad must arm ull=true",
            shouldEnableVideoUltraLowLatency(
                isForeground = true,
                gamepadActive = true,
                relativeMouseForced = false
            )
        )
        assertTrue(
            "foreground relative mouse must arm ull=true",
            shouldEnableVideoUltraLowLatency(
                isForeground = true,
                gamepadActive = false,
                relativeMouseForced = true
            )
        )
        assertFalse(
            "foreground without gamepad or relative mouse keeps ull=false",
            shouldEnableVideoUltraLowLatency(
                isForeground = true,
                gamepadActive = false,
                relativeMouseForced = false
            )
        )
    }

    @Test
    fun localAudioMuteAndBackgroundWakeRecoveryEnforceForegroundAndLockBoundaries() {
        // Background (onStop) always mutes local audio player even when user enabled audio.
        assertTrue(
            "backgrounded activity must mute local audio player",
            shouldMuteLocalAudioPlayer(isActivityInBackground = true, slotAudioEnabled = true)
        )
        assertTrue(
            shouldMuteLocalAudioPlayer(isActivityInBackground = true, slotAudioEnabled = false)
        )
        // Split-screen / PiP only runs onPause (not onStop -> isActivityInBackground = false):
        // local audio playback remains uninterrupted when user enabled audio, muted when user muted.
        assertFalse(
            "foreground / split-screen with audio enabled must stay unmuted",
            shouldMuteLocalAudioPlayer(isActivityInBackground = false, slotAudioEnabled = true)
        )
        assertTrue(
            "foreground with user-muted audio must stay muted",
            shouldMuteLocalAudioPlayer(isActivityInBackground = false, slotAudioEnabled = false)
        )

        // Surface-preserved wake recovery (onStart after screen-off >30s warm-pause grace):
        assertTrue(
            "resuming video from background on unlocked live stream must arm wake recovery",
            shouldArmBackgroundResumeFrameRecovery(
                resumedVideoFromBackground = true,
                stillPausedByBackground = false,
                isConnected = true,
                helloAcked = true,
                keepLiveStream = true,
                isMacLocked = false
            )
        )
        assertTrue(
            "transiently failed unpause (stillPausedByBackground=true) must arm wake recovery for retry",
            shouldArmBackgroundResumeFrameRecovery(
                resumedVideoFromBackground = false,
                stillPausedByBackground = true,
                isConnected = true,
                helloAcked = true,
                keepLiveStream = true,
                isMacLocked = false
            )
        )
        assertFalse(
            "normal foreground start without prior background pause does not arm resume recovery",
            shouldArmBackgroundResumeFrameRecovery(
                resumedVideoFromBackground = false,
                stillPausedByBackground = false,
                isConnected = true,
                helloAcked = true,
                keepLiveStream = true,
                isMacLocked = false
            )
        )
        assertFalse(
            "lock-screen / RFB session must not arm live-video resume watchdog",
            shouldArmBackgroundResumeFrameRecovery(
                resumedVideoFromBackground = true,
                stillPausedByBackground = false,
                isConnected = true,
                helloAcked = true,
                keepLiveStream = false,
                isMacLocked = false
            )
        )
        assertFalse(
            "macOS locked session must not arm live-video resume watchdog",
            shouldArmBackgroundResumeFrameRecovery(
                resumedVideoFromBackground = true,
                stillPausedByBackground = false,
                isConnected = true,
                helloAcked = true,
                keepLiveStream = true,
                isMacLocked = true
            )
        )

        // Preserved-Surface NDK wake must seed telemetry baseline from pre-resume stats[0] so
        // stale pre-background decoded frames never clear awaitingSurfaceResumeFrame prematurely.
        val seededBaseline = resolveNdkTelemetryInitialDecodedCount(
            armResumeRecovery = true,
            preResumeDecodedCount = 1_500L
        )
        assertEquals(1_500L, seededBaseline)
        assertEquals(
            0L,
            resolveNdkTelemetryInitialDecodedCount(
                armResumeRecovery = false,
                preResumeDecodedCount = 1_500L
            )
        )
        val staleStats = longArrayOf(1_500L, 12L, 40L, 0L, 2600L, 1200L, 0L, 999_000L)
        assertNull(
            "pre-background decoded frame count must NOT trigger onActiveHostFrameRendered",
            app.vela.android.session.ndkRenderedGopStartNs(staleStats, seededBaseline)
        )
        val freshPostResumeStats = longArrayOf(1_501L, 13L, 1L, 0L, 2600L, 1200L, 0L, 1_234_567L)
        assertEquals(
            1_234_567L,
            app.vela.android.session.ndkRenderedGopStartNs(freshPostResumeStats, seededBaseline)
        )
    }
}
