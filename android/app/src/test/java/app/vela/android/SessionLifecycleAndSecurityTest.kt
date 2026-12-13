package app.vela.android

import app.vela.android.prefs.DeviceFormFactor
import app.vela.android.prefs.SavedVelaHost
import app.vela.android.prefs.TargetDisplaySpec
import app.vela.android.security.VelaCredentialVault
import app.vela.android.session.HostSessionSlot
import app.vela.android.session.HostSessionSpec
import app.vela.android.session.HostSessionTransport
import app.vela.android.session.MultiHostSessionHub
import app.vela.android.session.PendingIncomingFileOffer
import app.vela.android.session.VirtualDisplayOrientationSpec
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
        hub.onSlotHelloAcked("mac-1", connectGeneration = gen1)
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
            registry.cleanupHost("host-b")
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
}
