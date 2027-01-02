package app.vela.android.session

import android.content.res.Configuration
import app.vela.android.prefs.DeviceFormFactor
import app.vela.android.prefs.DisplayZoomPreset
import app.vela.android.prefs.VelaDisplayProfile
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs

class TabletPortraitOrientationTest {

    private class RecordingOrientationTransport : HostSessionTransport<String> {
        val sentOrientations = mutableListOf<VirtualDisplayOrientationSpec>()
        val sentDisplayTargets = mutableListOf<String>()
        var failNextSendOrientation = false

        override fun attachVideoSurface(surface: String): Boolean = true
        override fun detachVideoSurface() = Unit
        override fun sendVideoStreamControl(paused: Boolean): Boolean = true
        override fun sendDisplayTarget(target: String): Boolean {
            sentDisplayTargets.add(target)
            return true
        }
        override fun sendOrientation(portrait: Boolean, width: Int, height: Int, scale: Int): Boolean {
            if (failNextSendOrientation) {
                failNextSendOrientation = false
                return false
            }
            sentOrientations.add(VirtualDisplayOrientationSpec(portrait, width, height, scale))
            return true
        }
        override fun sendAudioControl(enabled: Boolean): Boolean = true
        override fun sendAudioMicControl(micEnabled: Boolean): Boolean = true
        override fun requestKeyframe(): Boolean = true
        override fun sendPing(tsUs: Long): Boolean = true
        override fun sendDisconnect(): Boolean = true
        override fun disconnect() = Unit
    }

    @Test
    fun galaxyTabS9UltraPortraitAndLandscapeSpecsAndDecoderConstraints() {
        // Galaxy Tab S9 Ultra: 2960x1848 @ 2.0x (~924dp sw) and 2.125x (~870dp sw)
        for (density in listOf(2.0f, 2.125f)) {
            for (preset in DisplayZoomPreset.entries) {
                val land = VelaDisplayProfile.computeTargetVirtualDisplay(2960, 1848, density, preset)
                val port = VelaDisplayProfile.computeTargetVirtualDisplay(1848, 2960, density, preset)

                assertEquals(DeviceFormFactor.TABLET, land.formFactor)
                assertEquals(DeviceFormFactor.TABLET, port.formFactor)
                assertFalse(land.isPortrait)
                assertTrue(port.isPortrait)
                assertTrue("Portrait height must exceed width", port.pixelHeight > port.pixelWidth)
                assertTrue("Landscape width must exceed height", land.pixelWidth > land.pixelHeight)
                assertEquals("Exact transpose width", land.pixelHeight, port.pixelWidth)
                assertEquals("Exact transpose height", land.pixelWidth, port.pixelHeight)
                val align = if (preset == DisplayZoomPreset.NATIVE) 2 else 16
                assertEquals(0, port.pixelWidth % align)
                assertEquals(0, port.pixelHeight % align)
                assertEquals(0, port.pixelWidth % 2)
                assertEquals(0, port.pixelHeight % 2)
                assertEquals(2, port.scale)

                val containerAspect = 2960.0 / 1848.0
                val portAspect = port.pixelHeight.toDouble() / port.pixelWidth.toDouble()
                assertTrue(
                    "Portrait aspect ratio mismatch: $portAspect vs $containerAspect",
                    abs(portAspect - containerAspect) / containerAspect <= 0.02
                )
            }
        }

        val stdPort = VelaDisplayProfile.computeTargetVirtualDisplay(1848, 2960, 2.0f, DisplayZoomPreset.STANDARD)
        assertEquals(1856, stdPort.pixelWidth)
        assertEquals(2960, stdPort.pixelHeight)

        // Snapdragon 8 Gen 2 (8192x4320 hardware HEVC) keeps native 1:1 1856x2960 untouched!
        val unconstrainedSnapdragon = SessionOrientationGeometry.constrainVirtualDisplayForHardwareDecoder(
            spec = stdPort,
            limits = HardwareVideoSizeLimits(maxWidth = 8192, maxHeight = 4320)
        )
        assertEquals(stdPort, unconstrainedSnapdragon)

        // Mid-range tablet whose hardware HEVC decoder caps height at 2160 (4096x2160):
        // Landscape 2960x1856 stays untouched, while portrait 1856x2960 constrains proportionally to <=2160
        // so AMediaCodec/MediaCodec configure() never fails and freezes!
        val stdLand = VelaDisplayProfile.computeTargetVirtualDisplay(2960, 1848, 2.0f, DisplayZoomPreset.STANDARD)
        val cap4kLand = SessionOrientationGeometry.constrainVirtualDisplayForHardwareDecoder(
            spec = stdLand,
            limits = HardwareVideoSizeLimits(maxWidth = 4096, maxHeight = 2160)
        )
        assertEquals(stdLand, cap4kLand)

        val cap4kPort = SessionOrientationGeometry.constrainVirtualDisplayForHardwareDecoder(
            spec = stdPort,
            limits = HardwareVideoSizeLimits(maxWidth = 4096, maxHeight = 2160)
        )
        assertTrue(cap4kPort.isPortrait)
        assertTrue(cap4kPort.pixelHeight <= 2160)
        assertTrue(cap4kPort.pixelWidth <= 4096)
        assertTrue(cap4kPort.pixelHeight > cap4kPort.pixelWidth)
        assertEquals(0, cap4kPort.pixelWidth % 16)
        assertEquals(0, cap4kPort.pixelHeight % 16)
        val clampedAspect = cap4kPort.pixelHeight.toDouble() / cap4kPort.pixelWidth.toDouble()
        assertTrue(
            "Clamped portrait must preserve tablet aspect ratio: $clampedAspect",
            abs(clampedAspect - (2960.0 / 1848.0)) / (2960.0 / 1848.0) <= 0.02
        )
    }

    @Test
    fun onConfigurationChangedWithStalePreLayoutContainerReconcilesAndSendsExactPortraitSpec() {
        val reconciler = OrientationLayoutReconciler()
        val transport = RecordingOrientationTransport()
        val hub = MultiHostSessionHub<String> { transport to null }
        hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro"), makeActive = true)
        hub.onSlotConnected("mac-1", "192.168.1.42:47890", "LAN")
        hub.onSlotHelloAcked("mac-1")
        hub.onHostDisplaysUpdate(
            "mac-1",
            HostDisplaysUpdatePayload(
                displays = listOf(
                    HostDisplayOption("virtual", "虚拟副屏", 2960, 1856, 2, isPrimary = false, isVirtual = true),
                    HostDisplayOption("primary", "MacBook", 3024, 1964, 2, isPrimary = true, isVirtual = false)
                ),
                activeDisplayId = "virtual",
                virtualSupported = true
            )
        )
        val initialLand = VirtualDisplayOrientationSpec(isPortrait = false, pixelWidth = 2960, pixelHeight = 1856, scale = 2)
        hub.recordSyncedVirtualSpec("mac-1", initialLand)

        // 1. OS delivers onConfigurationChanged(PORTRAIT, 924x1480dp @2.0) while root container STILL holds
        //    stale pre-layout landscape dimensions (2960x1848)!
        val portraitNow = SessionOrientationGeometry.resolveConfigPortrait(
            screenWidthDp = 924,
            screenHeightDp = 1480,
            configOrientation = Configuration.ORIENTATION_PORTRAIT,
            fallbackWidthPx = 2960,
            fallbackHeightPx = 1848
        )
        assertTrue(portraitNow)
        val awaitingLayout = reconciler.onConfigurationChanged(
            portraitNow = portraitNow,
            configWidthDp = 924,
            configHeightDp = 1480,
            density = 2.0f,
            currentRootWidthPx = 2960,
            currentRootHeightPx = 1848
        )
        assertTrue("Stale pre-layout container must arm pending portrait reconciliation", awaitingLayout)
        assertEquals(true, reconciler.pendingConfigPortrait)

        // Effective container size immediately resolves portrait (not stale 2960x1848), so sync is NOT dropped!
        val (preLayoutW, preLayoutH) = reconciler.resolveTargetContainerSize(
            rootWidthPx = 2960,
            rootHeightPx = 1848,
            displayMetricsWidthPx = 2960, // even if displayMetrics lags too
            displayMetricsHeightPx = 1848,
            density = 2.0f
        )
        assertEquals(1848, preLayoutW)
        assertEquals(2960, preLayoutH)
        assertEquals(
            GeometrySyncTrigger.ORIENTATION_FLIP,
            reconciler.shouldTriggerGeometrySync(
                lastSentContainerW = 2960,
                lastSentContainerH = 1848,
                lastSentPortrait = false,
                candidateW = preLayoutW,
                candidateH = preLayoutH
            )
        )

        // 2. Intermediate stale OnLayoutChangeListener (e.g. More ModalBottomSheet dismissal while still 2960x1848)
        //    MUST be flagged STALE_PRE_LAYOUT so UI portrait state is never clobbered backward!
        assertEquals(ContainerLayoutDisposition.STALE_PRE_LAYOUT, reconciler.onContainerLayout(2960, 1848))
        assertEquals(true, reconciler.pendingConfigPortrait)
        assertTrue(
            SessionOrientationGeometry.resolveAuthoritativePortrait(
                configWidthDp = 924,
                configHeightDp = 1480,
                configOrientation = Configuration.ORIENTATION_PORTRAIT,
                rootWidthPx = 2960,
                rootHeightPx = 1848,
                pendingConfigPortrait = reconciler.pendingConfigPortrait
            )
        )

        // 3. Real rotated layout arrives (1848x2960) -> reconciler settles cleanly and dispatches SetOrientation!
        assertEquals(ContainerLayoutDisposition.SETTLED, reconciler.onContainerLayout(1848, 2960))
        assertNull(reconciler.pendingConfigPortrait)

        val (settledW, settledH) = reconciler.resolveTargetContainerSize(
            rootWidthPx = 1848,
            rootHeightPx = 2960,
            displayMetricsWidthPx = 1848,
            displayMetricsHeightPx = 2960,
            density = 2.0f
        )
        val targetSpec = VelaDisplayProfile.computeTargetVirtualDisplay(
            settledW,
            settledH,
            2.0f,
            DisplayZoomPreset.STANDARD
        )
        val virtSpec = VirtualDisplayOrientationSpec(
            isPortrait = targetSpec.isPortrait,
            pixelWidth = targetSpec.pixelWidth,
            pixelHeight = targetSpec.pixelHeight,
            scale = targetSpec.scale
        )

        // Simulate a transient transport failure: lastSyncedVirtualSpec must NOT be corrupted so retry sends!
        transport.failNextSendOrientation = true
        assertFalse(hub.syncVirtualOrientationIfNeeded("mac-1", virtSpec, orientationLocked = false))
        assertTrue(transport.sentOrientations.isEmpty())

        // Retry succeeds and sends exact portrait dimensions 1856x2960@2x!
        assertTrue(hub.syncVirtualOrientationIfNeeded("mac-1", virtSpec, orientationLocked = false))
        assertEquals(
            listOf(VirtualDisplayOrientationSpec(isPortrait = true, pixelWidth = 1856, pixelHeight = 2960, scale = 2)),
            transport.sentOrientations
        )

        // 4. Instant rotation back to landscape (2960x1848) emits landscape spec cleanly
        assertFalse(
            reconciler.onConfigurationChanged(
                portraitNow = false,
                configWidthDp = 1480,
                configHeightDp = 924,
                density = 2.0f,
                currentRootWidthPx = 2960,
                currentRootHeightPx = 1848
            )
        )
        assertEquals(
            GeometrySyncTrigger.ORIENTATION_FLIP,
            reconciler.shouldTriggerGeometrySync(
                lastSentContainerW = 1848,
                lastSentContainerH = 2960,
                lastSentPortrait = true,
                candidateW = 2960,
                candidateH = 1848
            )
        )
        val backToLand = VirtualDisplayOrientationSpec(isPortrait = false, pixelWidth = 2960, pixelHeight = 1856, scale = 2)
        assertTrue(hub.syncVirtualOrientationIfNeeded("mac-1", backToLand, orientationLocked = false))
        assertEquals(2, transport.sentOrientations.size)
        assertFalse(transport.sentOrientations.last().isPortrait)
        assertEquals(2960, transport.sentOrientations.last().pixelWidth)
        assertEquals(1856, transport.sentOrientations.last().pixelHeight)
    }

    @Test
    fun orientationVerifierHandlesDelayedOneUiRotationWithEscalationWithoutFalseRollback() {
        val store = SessionStateStore()
        store.initialize(
            hostId = "mac-1",
            hostName = "Studio Mac",
            hostOs = "macos",
            directTouchMode = false,
            remoteAudioEnabled = true,
            preferredRefreshHz = 120,
            displayPlacement = "right",
            clientCursorEnabled = true,
            videoColorMode = "auto",
            swapCtrlAndCmd = false,
            telemetryHudEnabled = false,
            isPortrait = false
        )
        val verifier = OrientationChangeVerifier()
        val reconciler = OrientationLayoutReconciler()

        // 1. User taps "转竖屏" on Galaxy Tab S9 Ultra in landscape (AUTO -> FORCE_PORTRAIT)
        val mode1 = store.rotateToOppositeOrientation()
        assertEquals(SessionOrientationMode.FORCE_PORTRAIT, mode1)
        assertFalse(store.current.orientationLocked)
        val token1 = verifier.begin(expectPortrait = true)

        // At 450ms (One UI shell transition still running after ModalBottomSheet dismissal):
        // Escalates once from SENSOR_PORTRAIT -> fixed PORTRAIT instead of falsely rolling back!
        val escalate = verifier.onEscalationCheck(token1, actualPortrait = false)
        assertEquals(OrientationVerifyOutcomeKind.ESCALATE_FIXED_ORIENTATION, escalate.kind)
        assertTrue(escalate.expectedPortrait)
        assertTrue("Verifier must remain pending after escalation", verifier.hasPending)

        // Duplicate escalation check for same token is a no-op
        assertEquals(
            OrientationVerifyOutcomeKind.NONE,
            verifier.onEscalationCheck(token1, actualPortrait = false).kind
        )

        // At 620ms, One UI finishes rotating to portrait -> CONFIRMED!
        val confirmed = verifier.onConfigurationChanged(actualPortrait = true)
        assertEquals(OrientationVerifyOutcomeKind.CONFIRMED, confirmed.kind)
        assertTrue(confirmed.expectedPortrait)
        assertFalse(verifier.hasPending)
        store.setPortrait(true)

        // Record toast at t=620ms -> SetOrientation toast at t=720ms is deduplicated, but allowed after 1500ms
        reconciler.recordConfirmedOrientationToast(isPortrait = true, nowMs = 620L)
        assertTrue(reconciler.shouldSuppressDuplicateOrientationToast(isPortrait = true, nowMs = 720L))
        assertFalse(reconciler.shouldSuppressDuplicateOrientationToast(isPortrait = false, nowMs = 720L))
        assertFalse(reconciler.shouldSuppressDuplicateOrientationToast(isPortrait = true, nowMs = 2_200L))

        // Late 1200ms timeout callback for already-confirmed token1 is ignored
        assertEquals(
            OrientationVerifyOutcomeKind.NONE,
            verifier.onVerifyTimeout(token1, actualPortrait = false).kind
        )

        // 2. User rotates back to landscape (FORCE_PORTRAIT -> FORCE_LANDSCAPE) and confirms on escalation check
        val mode2 = store.rotateToOppositeOrientation()
        assertEquals(SessionOrientationMode.FORCE_LANDSCAPE, mode2)
        val token2 = verifier.begin(expectPortrait = false)
        val confirmedAtEscalate = verifier.onEscalationCheck(token2, actualPortrait = false)
        assertEquals(OrientationVerifyOutcomeKind.CONFIRMED, confirmedAtEscalate.kind)
        assertFalse(confirmedAtEscalate.expectedPortrait)
        assertFalse(verifier.hasPending)
        store.setPortrait(false)

        // 3. Truly OS-blocked environment (DeX / Split-Screen / Keyboard lock):
        //    Escalates at 450ms, then rolls back cleanly at 1200ms -> AUTO (unlocked)!
        val mode3 = store.rotateToOppositeOrientation()
        assertEquals(SessionOrientationMode.FORCE_PORTRAIT, mode3)
        val token3 = verifier.begin(expectPortrait = true)
        assertEquals(
            OrientationVerifyOutcomeKind.ESCALATE_FIXED_ORIENTATION,
            verifier.onEscalationCheck(token3, actualPortrait = false).kind
        )
        val rolledBack = verifier.onVerifyTimeout(token3, actualPortrait = false)
        assertEquals(OrientationVerifyOutcomeKind.BLOCKED_ROLLBACK, rolledBack.kind)
        assertFalse(rolledBack.actualPortrait)
        store.rollbackBlockedOrientation(actualPortrait = rolledBack.actualPortrait)
        assertEquals(SessionOrientationMode.AUTO, store.current.orientationMode)
        assertFalse(store.current.orientationLocked)
        assertFalse(store.current.isPortrait)

        // 4. AUTO -> LOCKED -> AUTO transitions stay uncoupled
        assertTrue(store.toggleOrientationLocked())
        assertEquals(SessionOrientationMode.LOCKED, store.current.orientationMode)
        assertTrue(store.current.orientationLocked)
        assertFalse(store.toggleOrientationLocked())
        assertEquals(SessionOrientationMode.AUTO, store.current.orientationMode)
        assertFalse(store.current.orientationLocked)
    }

    @Test
    fun imeHeightFilterNeverSwallowsOrientationCrossingEvenOnSquareFoldable() {
        // Same-orientation IME shrink (width unchanged, height drops) -> true (ignore)
        assertTrue(
            SessionOrientationGeometry.isLikelyImeOnlyHeightChange(
                imeActive = true,
                lastSentContainerW = 2960,
                lastSentContainerH = 1848,
                newW = 2960,
                newH = 1100
            )
        )
        // Near-square foldable crossing landscape -> portrait while IME visible -> MUST return false!
        assertFalse(
            SessionOrientationGeometry.isLikelyImeOnlyHeightChange(
                imeActive = true,
                lastSentContainerW = 2000,
                lastSentContainerH = 1960,
                newW = 1960,
                newH = 2000
            )
        )
        // Tablet full 90-degree rotation while IME visible -> MUST return false!
        assertFalse(
            SessionOrientationGeometry.isLikelyImeOnlyHeightChange(
                imeActive = true,
                lastSentContainerW = 2960,
                lastSentContainerH = 1848,
                newW = 1848,
                newH = 2960
            )
        )
    }

    @Test
    fun ndkSurfaceFallbackGuardPreventsRotationDetachRaceWithoutBlockingRealFaults() {
        // Healthy newly attached NDK decoder: 7-element telemetry with fallbackTriggered == 0L
        val healthyTelemetry = longArrayOf(12L, 4L, 12L, 1L, 1856L, 2960L, 0L)
        assertFalse(
            "Stale detach-window frame must not tear down healthy freshly attached NDK decoder",
            NdkSurfaceFallbackGuard.shouldAcceptFallbackFromVideoFrame(
                ndkActive = true,
                ndkTelemetry = healthyTelemetry
            )
        )

        // Genuine NDK codec fault: fallbackTriggered == 1L -> MUST fall back to Kotlin MediaCodec!
        val faultedTelemetry = longArrayOf(0L, 4L, 1L, 0L, 1856L, 2960L, 1L)
        assertTrue(
            NdkSurfaceFallbackGuard.shouldAcceptFallbackFromVideoFrame(
                ndkActive = true,
                ndkTelemetry = faultedTelemetry
            )
        )

        // Legacy binary (null or <7 elements) -> safe fallback
        assertTrue(NdkSurfaceFallbackGuard.shouldAcceptFallbackFromVideoFrame(ndkActive = true, ndkTelemetry = null))
        assertTrue(
            NdkSurfaceFallbackGuard.shouldAcceptFallbackFromVideoFrame(
                ndkActive = true,
                ndkTelemetry = longArrayOf(1L, 1L, 1L, 1L)
            )
        )

        // Already on Kotlin route -> always deliver video frame to Kotlin presenter
        assertTrue(
            NdkSurfaceFallbackGuard.shouldAcceptFallbackFromVideoFrame(
                ndkActive = false,
                ndkTelemetry = healthyTelemetry
            )
        )

        // surfaceChanged on same surface must NOT re-attach when NDK is already healthy OR fallback is latched
        assertFalse(
            NdkSurfaceFallbackGuard.shouldAttemptNdkAttachOnSurfaceChanged(
                ndkActive = true,
                sameSurface = true,
                ndkFallbackLatchedForConnection = false
            )
        )
        assertFalse(
            NdkSurfaceFallbackGuard.shouldAttemptNdkAttachOnSurfaceChanged(
                ndkActive = false,
                sameSurface = true,
                ndkFallbackLatchedForConnection = true
            )
        )
        // New surface instance (after surfaceDestroyed -> surfaceCreated) or unlatched initial attach IS allowed
        assertTrue(
            NdkSurfaceFallbackGuard.shouldAttemptNdkAttachOnSurfaceChanged(
                ndkActive = false,
                sameSurface = false,
                ndkFallbackLatchedForConnection = false
            )
        )
        assertTrue(
            NdkSurfaceFallbackGuard.shouldAttemptNdkAttachOnSurfaceChanged(
                ndkActive = false,
                sameSurface = true,
                ndkFallbackLatchedForConnection = false
            )
        )
    }

    @Test
    fun resolveConfigPortraitPrioritizesDpThenOrientationThenFallbackPixels() {
        assertTrue(
            SessionOrientationGeometry.resolveConfigPortrait(
                screenWidthDp = 924,
                screenHeightDp = 1480,
                configOrientation = Configuration.ORIENTATION_LANDSCAPE, // stale orientation field
                fallbackWidthPx = 2960,
                fallbackHeightPx = 1848
            )
        )
        assertFalse(
            SessionOrientationGeometry.resolveConfigPortrait(
                screenWidthDp = 1480,
                screenHeightDp = 924,
                configOrientation = Configuration.ORIENTATION_PORTRAIT,
                fallbackWidthPx = 1848,
                fallbackHeightPx = 2960
            )
        )
        assertTrue(
            SessionOrientationGeometry.resolveConfigPortrait(
                screenWidthDp = 0,
                screenHeightDp = 0,
                configOrientation = Configuration.ORIENTATION_PORTRAIT,
                fallbackWidthPx = 2960,
                fallbackHeightPx = 1848
            )
        )
        assertFalse(
            SessionOrientationGeometry.resolveConfigPortrait(
                screenWidthDp = 0,
                screenHeightDp = 0,
                configOrientation = Configuration.ORIENTATION_UNDEFINED,
                fallbackWidthPx = 2960,
                fallbackHeightPx = 1848
            )
        )
        assertNotNull(SessionOrientationGeometry.probeHardwareHevcDecoderLimits())
    }

    @Test
    fun rotationTransitionCoordinatorDefersVirtualDisplayResizeUntilMatchingFrame() {
        val coord = RotationTransitionCoordinator()
        val token = coord.arm(
            targetPortrait = false,
            expectHostOrientationChange = true,
            layoutAlreadySettled = false,
            nowMs = 1_000L
        )
        assertTrue(coord.active)
        assertFalse(coord.layoutSettled)
        assertFalse(coord.hostFrameSettled)

        // DisplayChanged arrives early -> MUST defer resizing until matching frame renders.
        assertTrue(coord.onDisplayChanged(width = 2240, height = 1056, scale = 2))

        // Container layout settles to landscape, still waiting for host landscape frame.
        assertFalse(coord.onContainerLayoutSettled(widthPx = 2240, heightPx = 1056))
        assertTrue(coord.layoutSettled)

        // Stale portrait frame -> ignored, cover remains active.
        assertNull(coord.onRenderedFrame(frameWidth = 1056, frameHeight = 2240))
        assertTrue(coord.active)

        // Matching landscape frame -> commits atomically in one shot.
        val commit = coord.onRenderedFrame(frameWidth = 2240, frameHeight = 1056)
        assertNotNull(commit)
        assertEquals(2240, commit!!.width)
        assertEquals(1056, commit.height)
        assertEquals(2, commit.scale)
        assertFalse(coord.active)

        // Late timeout for already-consumed token is a no-op.
        assertNull(coord.onTimeout(token))
    }

    @Test
    fun rotationTransitionCoordinatorCompletesPhysicalImmediatelyAndRecoversOnTimeout() {
        val coord = RotationTransitionCoordinator()
        // Physical display does not expect host resolution change -> completes on layout settle.
        coord.arm(
            targetPortrait = true,
            expectHostOrientationChange = false,
            layoutAlreadySettled = false,
            nowMs = 2_000L
        )
        assertFalse(coord.onDisplayChanged(width = 3840, height = 2160, scale = 2))
        assertFalse(coord.onContainerLayoutSettled(widthPx = 2240, heightPx = 1056)) // still stale
        assertTrue(coord.onContainerLayoutSettled(widthPx = 1056, heightPx = 2240))
        val physicalCommit = coord.consumeIfReady()
        assertNotNull(physicalCommit)
        assertFalse(coord.active)

        // Timeout fallback returns deferred host dimensions so UI never gets stuck.
        val t2 = coord.arm(
            targetPortrait = false,
            expectHostOrientationChange = true,
            layoutAlreadySettled = true,
            nowMs = 5_000L
        )
        assertTrue(coord.onDisplayChanged(width = 2240, height = 1056, scale = 3))
        assertNull(coord.onTimeout(t2 + 99L))
        assertTrue(coord.active)
        val timeoutCommit = coord.onTimeout(t2)
        assertNotNull(timeoutCommit)
        assertEquals(2240, timeoutCommit!!.width)
        assertEquals(1056, timeoutCommit.height)
        assertEquals(3, timeoutCommit.scale)
        assertFalse(coord.active)
    }

    @Test
    fun backgroundAppSwitchNeverTriggersHostVirtualDisplayOrientationFlip() {
        // Switching from a landscape fullscreen game to a portrait launcher/chat app drops
        // foreground and/or window focus; host SetOrientation must be strictly suppressed so the
        // Windows virtual display never bounces 2600x1200 -> 1200x2600 -> 2600x1200.
        assertFalse(OrientationLayoutReconciler.canSyncHostGeometry(isForeground = false, hasWindowFocus = false))
        assertFalse(OrientationLayoutReconciler.canSyncHostGeometry(isForeground = false, hasWindowFocus = true))
        assertFalse(OrientationLayoutReconciler.canSyncHostGeometry(isForeground = true, hasWindowFocus = false))
        assertTrue(OrientationLayoutReconciler.canSyncHostGeometry(isForeground = true, hasWindowFocus = true))

        // First geometry sync after returning from background uses the full 250ms settle debounce
        // instead of 30ms so brief OEM app-switch rotation animations finish before checking host sync.
        assertEquals(
            250L,
            OrientationLayoutReconciler.resolveGeometrySyncDebounceMs(
                trigger = GeometrySyncTrigger.ORIENTATION_FLIP,
                orientationDebounceMs = 30L,
                resizeDebounceMs = 250L,
                resumeSettleActive = true
            )
        )
        assertEquals(
            30L,
            OrientationLayoutReconciler.resolveGeometrySyncDebounceMs(
                trigger = GeometrySyncTrigger.ORIENTATION_FLIP,
                orientationDebounceMs = 30L,
                resizeDebounceMs = 250L,
                resumeSettleActive = false
            )
        )
        assertEquals(
            250L,
            OrientationLayoutReconciler.resolveGeometrySyncDebounceMs(
                trigger = GeometrySyncTrigger.GEOMETRY_RESIZE,
                orientationDebounceMs = 30L,
                resizeDebounceMs = 250L,
                resumeSettleActive = false
            )
        )

        // Initial connect settling window (first 1500ms after connect) applies 400ms debounce so
        // rapid handheld orientation flips right after connect don't rebuild host VDD/MFT repeatedly.
        assertFalse(OrientationLayoutReconciler.isInitialConnectSettling(connectedAtMs = 0L, nowMs = 500L))
        assertTrue(OrientationLayoutReconciler.isInitialConnectSettling(connectedAtMs = 1_000L, nowMs = 1_000L))
        assertTrue(OrientationLayoutReconciler.isInitialConnectSettling(connectedAtMs = 1_000L, nowMs = 2_499L))
        assertFalse(OrientationLayoutReconciler.isInitialConnectSettling(connectedAtMs = 1_000L, nowMs = 2_500L))
        assertEquals(
            OrientationLayoutReconciler.INITIAL_CONNECT_ORIENTATION_DEBOUNCE_MS,
            OrientationLayoutReconciler.resolveGeometrySyncDebounceMs(
                trigger = GeometrySyncTrigger.ORIENTATION_FLIP,
                orientationDebounceMs = 30L,
                resizeDebounceMs = 250L,
                resumeSettleActive = false,
                initialConnectSettling = true
            )
        )
    }
}
