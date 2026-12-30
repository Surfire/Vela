package app.vela.android.session

import android.content.SharedPreferences
import app.vela.android.prefs.SavedVelaHost
import app.vela.android.prefs.VelaHostStore
import app.vela.android.service.VelaSessionService
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MultiHostSessionHubTest {

    private class FakeTransport : HostSessionTransport<String> {
        val events: MutableList<String> = java.util.Collections.synchronizedList(ArrayList())
        var attachedSurface: String? = null
        var disconnected = false
        var failVideoUnpause = false
        var failAudioEnable = false
        var onSendVideoStreamControl: ((Boolean) -> Unit)? = null
        var onSendAudioControl: ((Boolean) -> Unit)? = null

        override fun attachVideoSurface(surface: String): Boolean {
            attachedSurface = surface
            events.add("attach:$surface")
            return true
        }

        override fun detachVideoSurface() {
            attachedSurface = null
            events.add("detach")
        }

        override fun sendVideoStreamControl(paused: Boolean): Boolean {
            if (!paused && failVideoUnpause) {
                return false
            }
            events.add("video_paused:$paused")
            val hook = onSendVideoStreamControl
            onSendVideoStreamControl = null
            hook?.invoke(paused)
            return true
        }

        override fun sendDisplayTarget(target: String): Boolean {
            events.add("display_target:$target")
            return true
        }

        override fun sendOrientation(portrait: Boolean, width: Int, height: Int, scale: Int): Boolean {
            val ori = if (portrait) "portrait" else "landscape"
            events.add("orientation:$ori:${width}x${height}@${scale}x")
            return true
        }

        override fun requestDisplayThumbnails(maxWidth: Int, maxHeight: Int): Boolean {
            events.add("display_thumbnails:${maxWidth}x$maxHeight")
            return true
        }

        override fun sendAudioControl(enabled: Boolean): Boolean {
            if (enabled && failAudioEnable) {
                return false
            }
            events.add("audio:$enabled")
            val hook = onSendAudioControl
            onSendAudioControl = null
            hook?.invoke(enabled)
            return true
        }

        override fun sendAudioMicControl(micEnabled: Boolean): Boolean {
            events.add("mic:$micEnabled")
            return true
        }

        override fun requestKeyframe(): Boolean {
            events.add("keyframe")
            return true
        }

        override fun sendPing(tsUs: Long): Boolean {
            events.add("ping:$tsUs")
            return true
        }

        override fun sendDisconnect(): Boolean {
            events.add("send_disconnect")
            return true
        }

        override fun disconnect() {
            disconnected = true
            events.add("disconnect")
        }
    }

    private fun createHub(): Pair<MultiHostSessionHub<String>, MutableMap<String, FakeTransport>> {
        val transports = LinkedHashMap<String, FakeTransport>()
        val hub = MultiHostSessionHub<String>(
            isSurfaceValid = { it.isNotBlank() },
            transportFactory = { spec ->
                val tr = FakeTransport()
                transports[spec.hostId] = tr
                tr to null
            }
        )
        return hub to transports
    }

    private fun v06Displays(activeId: String = "virtual", includeVirtual: Boolean = true): HostDisplaysUpdatePayload {
        val list = buildList {
            if (includeVirtual) {
                add(HostDisplayOption("virtual", "虚拟副屏", 2560, 1440, 2, isPrimary = false, isVirtual = true))
            }
            add(HostDisplayOption("primary", "Built-in Display", 3024, 1964, 2, isPrimary = true, isVirtual = false))
            add(HostDisplayOption("physical:2", "Studio Display", 5120, 2880, 2, isPrimary = false, isVirtual = false))
        }
        return HostDisplaysUpdatePayload(
            displays = list,
            activeDisplayId = activeId,
            virtualSupported = includeVirtual
        )
    }

    @Test
    fun reconnectAcceptsFirstWindowsLockStillEvenAfterLateOldConnectionVideo() {
        val (hub, _) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "PC", "windows"), makeActive = true)!!
        slot.connectGeneration++
        val old = slot.connection.stillFrameGuard
        old.onVideoFrame(gopId = 8, frameId = 90, width = 1920, height = 1080)
        old.onCodecReleased()
        old.onStillCleared()
        assertNull(slot.connection.stillFrameGuard.snapshotIfAccepted(1, 1, 1920, 1080))
        val other = hub.openOrGetSlot(HostSessionSpec("other", "Other", "windows"), makeActive = false)!!
        other.connectGeneration = slot.connectGeneration
        hub.switchToHost("other")
        assertNotNull(hub.activeSlot!!.connection.stillFrameGuard.snapshotIfAccepted(1, 1, 1920, 1080))
        hub.switchToHost("win")
        assertNull(hub.activeSlot!!.connection.stillFrameGuard.snapshotIfAccepted(1, 1, 1920, 1080))

        val pending = old.snapshotIfAccepted(8, 91, 1920, 1080)!!
        assertTrue(old.isGenerationCurrent(pending, slot.connection.stillFrameGuard))

        slot.connectGeneration++
        assertFalse(old.isGenerationCurrent(pending, slot.connection.stillFrameGuard))
        // A callback that passed the slot gate before reconnect can finish after it.
        old.onVideoFrame(gopId = 9, frameId = 91, width = 1920, height = 1080)
        assertNotNull(slot.connection.stillFrameGuard.snapshotIfAccepted(1, 1, 1920, 1080))
        assertNotNull(slot.connection.stillFrameGuard.snapshotIfAccepted(1, 2, 1280, 720))
    }

    @Test
    fun windowsUnlockTimeoutIsAOneShotHandoffOnlyOnTheSendingConnection() {
        val (hub, _) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "PC", "windows"), makeActive = true)!!
        hub.onSlotConnected("win", "direct", "connected", currentSurface = null)
        hub.onSlotHelloAcked("win")
        val timeout = "control closed: QUIC read error: connection lost (timed out)"
        val standard = SessionDisconnectClassifier.DisconnectReasonKind.STANDARD
        val handoff = SessionDisconnectClassifier.DisconnectReasonKind.SESSION_HANDOFF
        for (state in listOf(DesktopStateKind.PRE_LOGON, DesktopStateKind.LOCKED)) {
            slot.desktopStateV2 = DesktopStateV2Payload(state = state)
            slot.onUnlockSubmission(true, 100L)
            slot.desktopStateV2 = DesktopStateV2Payload(state = DesktopStateKind.TRANSITIONING)
            assertEquals(handoff, slot.consumeDisconnectKind(timeout, 20_100L))
            assertEquals(standard, slot.consumeDisconnectKind(timeout, 20_101L))
        }
        slot.onUnlockSubmission(true, 100L)
        assertEquals(standard, slot.consumeDisconnectKind(timeout, 101L))
        slot.desktopStateV2 = DesktopStateV2Payload(state = DesktopStateKind.LOCKED)
        slot.onUnlockSubmission(true, 100L)
        assertEquals(standard, slot.consumeDisconnectKind("closed", 101L))
        for (reason in listOf(
            "control closed: closed by peer: session handoff (code 503)",
            "control closed: closed by peer: maintenance (code 503)",
            "control closed: closed by peer: session handoff failed (code 0)",
            "control closed: closed by peer: unexpected server shutdown (code 0)",
            "cancelled", "closed locally", "peer disconnected"
        )) {
            slot.onUnlockSubmission(true, 100L)
            assertEquals(reason, standard, slot.consumeDisconnectKind(reason, 101L))
        }
        slot.onUnlockSubmission(true, 100L)
        slot.clearUnlockHandoff() // Explicit unlock rejection.
        assertEquals(standard, slot.consumeDisconnectKind(timeout, 101L))
        slot.onUnlockSubmission(false, 100L)
        assertEquals(standard, slot.consumeDisconnectKind(timeout, 101L))
        slot.onUnlockSubmission(true, 100L)
        assertEquals(standard, slot.consumeDisconnectKind(timeout, 30_101L))
        slot.onUnlockSubmission(true, 100L)
        assertEquals(SessionDisconnectClassifier.DisconnectReasonKind.AUTH_REJECTED,
            slot.consumeDisconnectKind("401 unauthorized", 101L))
        slot.onUnlockSubmission(true, 100L)
        slot.connectGeneration++
        assertEquals(standard, slot.consumeDisconnectKind(timeout, 101L))
        slot.onUnlockSubmission(true, 100L)
        slot.intentionalDisconnect = true
        assertEquals(standard, slot.consumeDisconnectKind(timeout, 101L))
        slot.intentionalDisconnect = false
        slot.onUnlockSubmission(true, 100L)
        val mac = hub.openOrGetSlot(HostSessionSpec("mac", "Mac", "macos"), makeActive = true)!!
        hub.onSlotConnected("mac", "direct", "connected", currentSurface = null)
        hub.onSlotHelloAcked("mac")
        mac.desktopStateV2 = DesktopStateV2Payload(state = DesktopStateKind.LOCKED)
        mac.onUnlockSubmission(true, 100L)
        assertEquals(standard, mac.consumeDisconnectKind(timeout, 101L))
        hub.switchToHost("win", currentSurface = null)
        assertEquals(standard, slot.consumeDisconnectKind(timeout, 101L))
        assertEquals(handoff, slot.consumeDisconnectKind("session handoff", 102L))
    }

    @Test
    fun enforcesMaxFourConcurrentHostsAndSingleActiveSurfaceOwnership() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        val mac = hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro", "macos"), makeActive = true)
        assertNotNull(mac)
        assertTrue(hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接", currentSurface = surface))
        assertEquals(HostSlotStatus.HANDSHAKING, mac!!.status)
        assertFalse(mac.isConnected)
        assertNotNull(hub.onSlotHelloAcked("mac-1"))
        assertEquals(HostSlotStatus.ACTIVE, mac.status)
        assertTrue(mac.isConnected)
        hub.onHostCapabilities("mac-1", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "virtual"))

        // Open Windows host in background (warm standby) - must NOT steal active surface
        val win = hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = false)
        assertNotNull(win)
        assertFalse(hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface))
        assertEquals(HostSlotStatus.HANDSHAKING, win!!.status)
        assertFalse(win.isConnected)
        assertNotNull(hub.onSlotHelloAcked("win-1"))
        assertEquals(HostSlotStatus.WARM_STANDBY, win.status)
        assertTrue(win.isConnected)
        hub.onHostCapabilities("win-1", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        val winDisplaysRes = hub.onHostDisplaysUpdate("win-1", v06Displays(activeId = "virtual"))
        assertNotNull(winDisplaysRes)
        assertTrue("Background v0.6 host must immediately pause video when capability arrives", winDisplaysRes!!.pausedForStandby)

        // Single-owner surface invariant: ONLY mac-1 holds the surface
        assertEquals("mac-1", hub.activeHostId)
        assertEquals(surface, transports["mac-1"]!!.attachedSurface)
        assertNull(transports["win-1"]!!.attachedSurface)
        assertEquals(1, hub.standbyCount)
        assertTrue(transports["win-1"]!!.events.contains("audio:false"))
        assertTrue(transports["win-1"]!!.events.contains("video_paused:true"))

        // Open 3rd and 4th hosts (within cap), 5th host rejected
        assertNotNull(hub.openOrGetSlot(HostSessionSpec("host-3", "Mac Mini", "macos"), makeActive = false))
        assertNotNull(hub.openOrGetSlot(HostSessionSpec("host-4", "Workstation", "windows"), makeActive = false))
        assertEquals(4, hub.slotCount)
        assertNull(hub.openOrGetSlot(HostSessionSpec("host-5", "Extra PC", "windows"), makeActive = false))
        assertEquals(4, hub.slotCount)
    }

    @Test
    fun instantHostSwitchPausesOutgoingAndResumesIncomingWithKeyframeAndAudio() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro", "macos"), initialAudioEnabled = true, makeActive = true)
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("mac-1")
        hub.onHostCapabilities("mac-1", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "virtual"))

        hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), initialAudioEnabled = true, makeActive = false)
        hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("win-1")
        hub.onHostCapabilities("win-1", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("win-1", v06Displays(activeId = "virtual"))

        transports["mac-1"]!!.events.clear()
        transports["win-1"]!!.events.clear()

        val switched = hub.switchToHost("win-1", currentSurface = surface)
        assertNotNull(switched)
        assertTrue(switched!!.switched)
        assertEquals("mac-1", switched.previousHostId)
        assertEquals("win-1", switched.activeHostId)
        assertTrue(switched.attachedNdkSurface)

        // Outgoing mac-1: detached surface -> paused video -> muted audio -> WARM_STANDBY
        assertNull(transports["mac-1"]!!.attachedSurface)
        assertEquals(HostSlotStatus.WARM_STANDBY, hub.getSlot("mac-1")!!.status)
        assertEquals(
            listOf("detach", "video_paused:true", "audio:false"),
            transports["mac-1"]!!.events
        )

        // Incoming win-1 (v0.6): attached surface FIRST -> unpaused video (host emits IDR directly,
        // NO redundant RequestKeyframe!) -> audio restored -> ACTIVE
        assertEquals(surface, transports["win-1"]!!.attachedSurface)
        assertEquals(HostSlotStatus.ACTIVE, hub.getSlot("win-1")!!.status)
        assertEquals(
            listOf("attach:$surface", "video_paused:false", "audio:true"),
            transports["win-1"]!!.events
        )
        assertFalse("v0.6 resume must not send redundant RequestKeyframe", transports["win-1"]!!.events.contains("keyframe"))

        // Keepalive pings target ONLY warm-standby slots (mac-1), never active slot (win-1)
        transports["mac-1"]!!.events.clear()
        transports["win-1"]!!.events.clear()
        assertEquals(1, hub.sendStandbyKeepalivePings(123_456L))
        assertEquals(listOf("ping:123456"), transports["mac-1"]!!.events)
        assertTrue(transports["win-1"]!!.events.isEmpty())
    }

    @Test
    fun legacyV05HostNeverReceivesDisplayTargetOrVideoStreamControl() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        // Legacy v0.5 host: connects and sends HostCapabilities, but NEVER emits HostDisplaysUpdate
        hub.openOrGetSlot(HostSessionSpec("legacy-mac", "Old Mac", "macos"), makeActive = true)
        hub.onSlotConnected("legacy-mac", "192.168.1.15:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("legacy-mac")
        hub.onHostCapabilities("legacy-mac", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = false)

        // Display target request must be refused silently without sending anything on wire
        assertFalse(hub.requestDisplayTarget("legacy-mac", "primary"))
        assertFalse(transports["legacy-mac"]!!.events.any { it.startsWith("display_target:") })

        // Switching away to a second host must detach surface & mute audio, but NEVER send VideoStreamControl
        hub.openOrGetSlot(HostSessionSpec("win-new", "Windows 11", "windows"), makeActive = false)
        hub.onSlotConnected("win-new", "192.168.1.25:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("win-new")
        transports["legacy-mac"]!!.events.clear()

        hub.switchToHost("win-new", currentSurface = surface)
        assertEquals(listOf("detach", "audio:false"), transports["legacy-mac"]!!.events)
        assertFalse(transports["legacy-mac"]!!.events.any { it.startsWith("video_paused:") })

        // Switching back to legacy v0.5 host must NOT send VideoStreamControl(paused = false)
        transports["legacy-mac"]!!.events.clear()
        hub.switchToHost("legacy-mac", currentSurface = surface)
        assertFalse(transports["legacy-mac"]!!.events.any { it.startsWith("video_paused:") })
        assertTrue(transports["legacy-mac"]!!.events.contains("attach:$surface"))
        assertTrue(transports["legacy-mac"]!!.events.contains("keyframe"))
    }

    @Test
    fun displayThumbnailsRequestTargetsOnlyConnectedV06SlotsWithThrottle() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        // Connected v0.6 active slot
        hub.openOrGetSlot(HostSessionSpec("mac-v06", "MacBook Pro", "macos"), makeActive = true)
        hub.onSlotConnected("mac-v06", "10.0.0.1:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("mac-v06")
        hub.onHostDisplaysUpdate("mac-v06", v06Displays(activeId = "virtual"))

        // Connected v0.6 standby slot
        hub.openOrGetSlot(HostSessionSpec("win-v06", "Windows PC", "windows"), makeActive = false)
        hub.onSlotConnected("win-v06", "10.0.0.2:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("win-v06")
        hub.onHostDisplaysUpdate("win-v06", v06Displays(activeId = "primary"))

        // Connected legacy v0.5 slot (must NOT receive DisplayThumbnailsRequest)
        hub.openOrGetSlot(HostSessionSpec("old-mac", "Legacy Mac", "macos"), makeActive = false)
        hub.onSlotConnected("old-mac", "10.0.0.3:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("old-mac")

        transports.values.forEach { it.events.clear() }

        // First call at t=10_000ms queries both v0.6 slots only
        val firstSent = hub.requestDisplayThumbnailsFromAllV06Slots(384, 240, nowMs = 10_000L)
        assertEquals(2, firstSent)
        assertEquals(listOf("display_thumbnails:384x240"), transports["mac-v06"]!!.events)
        assertEquals(listOf("display_thumbnails:384x240"), transports["win-v06"]!!.events)
        assertTrue(transports["old-mac"]!!.events.isEmpty())

        // Second call within 2.5s throttle window sends 0
        val throttledSent = hub.requestDisplayThumbnailsFromAllV06Slots(384, 240, nowMs = 11_500L)
        assertEquals(0, throttledSent)

        // Third call after 2.5s window succeeds again
        val afterThrottle = hub.requestDisplayThumbnailsFromAllV06Slots(384, 240, nowMs = 12_600L)
        assertEquals(2, afterThrottle)
    }

    @Test
    fun displayTargetAutoAppliesSavedPhysicalPreferenceWithoutVirtualFallbackBounceStorm() {
        val (hub, transports) = createHub()

        // Host A: mobile default ("virtual") or explicitly saved "virtual"; host already tried virtual on Hello
        // and fell back to "primary" -> MUST NOT auto-bounce DisplayTargetControl("virtual") on initial update!
        hub.openOrGetSlot(
            HostSessionSpec("host-a", "Windows PC", "windows", preferredDisplayTarget = null),
            makeActive = true
        )
        hub.onSlotConnected("host-a", "10.0.0.10:47890", "已连接")
        hub.onSlotHelloAcked("host-a")
        val resA = hub.onHostDisplaysUpdate("host-a", v06Displays(activeId = "primary", includeVirtual = true))
        assertNull("Fallback to primary after Hello must NOT auto-bounce to virtual", resA?.autoSwitchedTarget)
        assertTrue(
            "Zero DisplayTargetControl packets should be sent on virtual->primary fallback",
            transports["host-a"]!!.events.isEmpty()
        )

        // Explicit user-initiated switch to "virtual" STILL works when tapped manually
        assertTrue(hub.requestDisplayTarget("host-a", "virtual"))
        assertEquals(listOf("display_target:virtual"), transports["host-a"]!!.events)

        // Reconnect with saved preferredDisplayTarget = "virtual" where Windows falls back again -> STILL no storm!
        hub.onSlotDisconnected("host-a")
        transports["host-a"]!!.events.clear()
        hub.onSlotConnected("host-a", "10.0.0.10:47890", "已自动重连")
        hub.onSlotHelloAcked("host-a")
        val resAReconnect = hub.onHostDisplaysUpdate("host-a", v06Displays(activeId = "primary", includeVirtual = true))
        assertNull("Reconnect fallback to primary must NOT trigger DisplayTargetControl storm", resAReconnect?.autoSwitchedTarget)
        assertTrue(transports["host-a"]!!.events.isEmpty())

        // Host B: user previously saved physical "primary"; host boots on "virtual" -> auto-switch to "primary"!
        hub.openOrGetSlot(
            HostSessionSpec("host-b", "Windows PC 2", "windows", preferredDisplayTarget = "primary"),
            makeActive = false
        )
        hub.onSlotConnected("host-b", "10.0.0.20:47890", "已连接")
        hub.onSlotHelloAcked("host-b")
        val resB = hub.onHostDisplaysUpdate("host-b", v06Displays(activeId = "virtual", includeVirtual = true))
        assertEquals("primary", resB?.autoSwitchedTarget)
        assertTrue(transports["host-b"]!!.events.contains("display_target:primary"))

        // Subsequent HostDisplaysUpdate on same connection does NOT re-trigger auto-switch loop
        transports["host-b"]!!.events.clear()
        val resB2 = hub.onHostDisplaysUpdate("host-b", v06Displays(activeId = "primary", includeVirtual = true))
        assertNull(resB2?.autoSwitchedTarget)
        assertTrue(transports["host-b"]!!.events.isEmpty())

        // Host B2: user previously saved specific secondary physical monitor "physical:2" -> auto-switch!
        hub.openOrGetSlot(
            HostSessionSpec("host-b2", "Mac Studio", "macos", preferredDisplayTarget = "physical:2"),
            makeActive = false
        )
        hub.onSlotConnected("host-b2", "10.0.0.25:47890", "已连接")
        hub.onSlotHelloAcked("host-b2")
        val resB2Init = hub.onHostDisplaysUpdate("host-b2", v06Displays(activeId = "virtual", includeVirtual = true))
        assertEquals("physical:2", resB2Init?.autoSwitchedTarget)
        assertTrue(transports["host-b2"]!!.events.contains("display_target:physical:2"))

        // Host C: virtual display NOT supported -> never sends invalid "virtual" target
        hub.openOrGetSlot(
            HostSessionSpec("host-c", "Headless Win", "windows", preferredDisplayTarget = null),
            makeActive = false
        )
        hub.onSlotConnected("host-c", "10.0.0.30:47890", "已连接")
        hub.onSlotHelloAcked("host-c")
        val resC = hub.onHostDisplaysUpdate("host-c", v06Displays(activeId = "primary", includeVirtual = false))
        assertNull(resC?.autoSwitchedTarget)
        assertFalse(transports["host-c"]!!.events.any { it.startsWith("display_target:") })
    }

    @Test
    fun closingActiveSlotFallsBackSmoothlyAndClosingLastEndsSession() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro", "macos"), makeActive = true)
        hub.onSlotConnected("mac-1", "10.0.0.1:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("mac-1")
        hub.onHostDisplaysUpdate("mac-1", v06Displays())

        hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = false)
        hub.onSlotConnected("win-1", "10.0.0.2:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("win-1")
        hub.onHostDisplaysUpdate("win-1", v06Displays())

        // Close active mac-1 -> should disconnect mac-1 and smoothly activate win-1
        val closeMac = hub.closeSlot("mac-1", currentSurface = surface)
        assertNotNull(closeMac)
        assertFalse(closeMac!!.shouldFinishSession)
        assertEquals("win-1", closeMac.newActiveSlot?.hostId)
        assertEquals("win-1", hub.activeHostId)
        assertTrue(transports["mac-1"]!!.disconnected)
        assertEquals(surface, transports["win-1"]!!.attachedSurface)
        assertEquals(HostSlotStatus.ACTIVE, hub.getSlot("win-1")!!.status)

        // Close last remaining win-1 -> should signal session finish
        val closeWin = hub.closeSlot("win-1", currentSurface = surface)
        assertNotNull(closeWin)
        assertTrue(closeWin!!.shouldFinishSession)
        assertNull(closeWin.newActiveSlot)
        assertNull(hub.activeHostId)
        assertTrue(transports["win-1"]!!.disconnected)
    }

    @Test
    fun serviceNotificationAndPerHostDisplayTargetPrefsPersistCleanly() {
        assertEquals(
            "已连接 Windows PC（+1 台待机）",
            VelaSessionService.formatNotificationContentText("Windows PC", "192.168.1.20:47890", standbyCount = 1)
        )
        assertEquals(
            "已连接 MacBook Pro",
            VelaSessionService.formatNotificationContentText("MacBook Pro", "192.168.1.10:47890", standbyCount = 0)
        )

        val prefs = InMemorySharedPreferences()
        val (_, saved) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "Windows PC",
            lanIp = "192.168.1.20",
            remoteIp = "",
            port = 47890,
            fingerprint = "a".repeat(64),
            p2pEndpointId = "",
            hostOs = "windows"
        )
        assertNull(saved.preferredDisplayTarget)
        assertEquals("virtual", saved.effectivePreferredDisplayTarget)

        val updatedSnap = VelaHostStore.updateHostMetadata(
            prefs = prefs,
            hostId = saved.id,
            preferredDisplayTarget = "primary"
        )
        assertEquals("primary", updatedSnap.hosts.single().preferredDisplayTarget)
        assertEquals("primary", updatedSnap.hosts.single().effectivePreferredDisplayTarget)

        // Upsert preserves saved preferredDisplayTarget
        val (reloadedSnap, _) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "Windows PC",
            lanIp = "192.168.1.21",
            remoteIp = "",
            port = 47890,
            fingerprint = "a".repeat(64),
            p2pEndpointId = "",
            hostOs = "windows"
        )
        assertEquals("primary", reloadedSnap.hosts.single().preferredDisplayTarget)
    }

    @Test
    fun switchingBackToVirtualAfterRotatingOnPhysicalMonitorSyncsOrientationBeforeDisplayTarget() {
        val (hub, transports) = createHub()
        val portrait = VirtualDisplayOrientationSpec(isPortrait = true, pixelWidth = 1260, pixelHeight = 2800, scale = 3)
        val landscape = VirtualDisplayOrientationSpec(isPortrait = false, pixelWidth = 2800, pixelHeight = 1260, scale = 3)

        hub.openOrGetSlot(
            spec = HostSessionSpec("mac-1", "MacBook Pro", "macos", lanIp = "192.168.1.10"),
            makeActive = true
        )
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接", currentSurface = "surface-main")
        hub.onSlotHelloAcked("mac-1")
        hub.recordSyncedVirtualSpec("mac-1", portrait)
        hub.onHostDisplaysUpdate(
            "mac-1",
            HostDisplaysUpdatePayload(
                displays = listOf(
                    HostDisplayOption("virtual", "虚拟副屏", 1260, 2800, 3, isPrimary = false, isVirtual = true),
                    HostDisplayOption("primary", "Built-in Display", 3456, 2234, 2, isPrimary = true, isVirtual = false)
                ),
                activeDisplayId = "virtual",
                virtualSupported = true
            )
        )

        // 1. Switch to physical primary -> no orientation sent
        val tr = transports["mac-1"]!!
        tr.events.clear()
        assertTrue(hub.requestDisplayTarget("mac-1", "primary", desiredVirtualSpec = portrait))
        assertEquals(listOf("display_target:primary"), tr.events)

        // 2. While on physical primary, phone rotates to Landscape -> syncVirtualOrientationIfNeeded is a no-op
        tr.events.clear()
        assertFalse(hub.syncVirtualOrientationIfNeeded("mac-1", landscape))
        assertTrue(tr.events.isEmpty())

        // 3. Switch back to virtual while still Landscape -> MUST send SetOrientation(landscape) BEFORE DisplayTargetControl(virtual)!
        assertTrue(hub.requestDisplayTarget("mac-1", "virtual", desiredVirtualSpec = landscape, orientationLocked = false))
        assertEquals(
            listOf("orientation:landscape:2800x1260@3x", "display_target:virtual"),
            tr.events
        )

        // 4. Switching to primary and back to virtual WITHOUT rotating sends zero redundant SetOrientation
        tr.events.clear()
        assertTrue(hub.requestDisplayTarget("mac-1", "primary", desiredVirtualSpec = landscape))
        assertTrue(hub.requestDisplayTarget("mac-1", "virtual", desiredVirtualSpec = landscape))
        assertEquals(listOf("display_target:primary", "display_target:virtual"), tr.events)

        // 5. Orientation lock prevents sending SetOrientation when switching back to virtual
        tr.events.clear()
        assertTrue(hub.requestDisplayTarget("mac-1", "primary", desiredVirtualSpec = portrait, orientationLocked = true))
        assertTrue(hub.requestDisplayTarget("mac-1", "virtual", desiredVirtualSpec = portrait, orientationLocked = true))
        assertEquals(listOf("display_target:primary", "display_target:virtual"), tr.events)

        // 6. Unlocking orientation immediately syncs the pending portrait spec
        tr.events.clear()
        assertTrue(hub.syncVirtualOrientationIfNeeded("mac-1", portrait, orientationLocked = false))
        assertEquals(listOf("orientation:portrait:1260x2800@3x"), tr.events)
    }

    @Test
    fun switchingBackToStandbyHostVirtualDisplayAfterPhoneRotationSyncsOrientation() {
        val (hub, transports) = createHub()
        val portrait = VirtualDisplayOrientationSpec(isPortrait = true, pixelWidth = 1260, pixelHeight = 2800, scale = 3)
        val landscape = VirtualDisplayOrientationSpec(isPortrait = false, pixelWidth = 2800, pixelHeight = 1260, scale = 3)

        hub.openOrGetSlot(HostSessionSpec("mac-1", "Mac", "macos", lanIp = "192.168.1.10"), makeActive = true)
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接", currentSurface = "surface-main")
        hub.onSlotHelloAcked("mac-1")
        hub.recordSyncedVirtualSpec("mac-1", portrait)
        hub.onHostDisplaysUpdate(
            "mac-1",
            HostDisplaysUpdatePayload(
                displays = listOf(HostDisplayOption("virtual", "虚拟副屏", 1260, 2800, 3, false, true)),
                activeDisplayId = "virtual",
                virtualSupported = true
            )
        )

        // Switch to Windows host, rotate phone to Landscape, then switch back to Mac
        hub.openOrGetSlot(HostSessionSpec("win-1", "Win", "windows", lanIp = "192.168.1.20"), makeActive = true)
        hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = "surface-main")
        hub.onSlotHelloAcked("win-1")
        hub.recordSyncedVirtualSpec("win-1", landscape)

        val macTr = transports["mac-1"]!!
        macTr.events.clear()
        hub.switchToHost("mac-1", currentSurface = "surface-main")
        assertTrue(hub.syncVirtualOrientationIfNeeded("mac-1", landscape, orientationLocked = false))
        assertTrue(macTr.events.contains("orientation:landscape:2800x1260@3x"))
    }

    @Test
    fun standbyDisconnectResetsV06ControlsAndConnectedAddrSoReconnectEmitsNoPreHelloVideoControl() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro", "macos"), makeActive = true)
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("mac-1")
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "virtual"))

        hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = false)
        hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("win-1")
        hub.onHostDisplaysUpdate("win-1", v06Displays(activeId = "virtual"))
        assertTrue(hub.getSlot("win-1")!!.supportsV06Controls)
        assertEquals("192.168.1.20:47890", hub.getSlot("win-1")!!.connectedAddr)

        // Disconnect standby slot -> MUST reset supportsV06Controls and clear connectedAddr
        hub.onSlotDisconnected("win-1", authRejected = false, statusText = "连接已断开")
        val winSlot = hub.getSlot("win-1")!!
        assertFalse("onSlotDisconnected must reset supportsV06Controls", winSlot.supportsV06Controls)
        assertEquals("onSlotDisconnected must clear connectedAddr", "", winSlot.connectedAddr)

        // Standby reconnect: onSlotConnected runs BEFORE sendHello -> MUST emit ZERO VideoStreamControl frames!
        transports["win-1"]!!.events.clear()
        hub.onSlotConnected("win-1", "192.168.1.21:47890", "已自动重连", currentSurface = surface)
        assertFalse(
            "Standby reconnect must NOT emit VideoStreamControl before Hello",
            transports["win-1"]!!.events.any { it.startsWith("video_paused:") }
        )

        // Once HelloAck + HostDisplaysUpdate arrive post-Hello, standby video is paused cleanly
        hub.onSlotHelloAcked("win-1")
        val displaysRes = hub.onHostDisplaysUpdate("win-1", v06Displays(activeId = "virtual"))
        assertTrue(displaysRes!!.pausedForStandby)
        assertTrue(transports["win-1"]!!.events.contains("video_paused:true"))
    }

    @Test
    fun concurrentSlotMutationsAndStandbyPingsOrSurfaceDetachesNeverThrow() {
        val hub = MultiHostSessionHub<String>(
            isSurfaceValid = { it.isNotBlank() },
            transportFactory = { FakeTransport() to null }
        )
        val errors = java.util.concurrent.CopyOnWriteArrayList<Throwable>()
        val stop = java.util.concurrent.atomic.AtomicBoolean(false)
        val pool = java.util.concurrent.Executors.newFixedThreadPool(6)
        val mutatorsDone = java.util.concurrent.CountDownLatch(2)
        val done = java.util.concurrent.CountDownLatch(6)

        // Mutator threads: openOrGetSlot, onSlotConnected, onSlotHelloAcked, switchToHost, onSlotDisconnected, closeSlot
        repeat(2) { workerIdx ->
            pool.execute {
                try {
                    val hostIds = listOf("h-1", "h-2", "h-3", "h-4")
                    repeat(200) { iter ->
                        val id = hostIds[(iter + workerIdx) % hostIds.size]
                        hub.openOrGetSlot(HostSessionSpec(id, "Host $id", "macos"), makeActive = iter % 2 == 0)
                        hub.onSlotConnected(id, "192.168.1.${10 + iter % 20}:47890", "ok", currentSurface = "surf")
                        hub.onSlotHelloAcked(id)
                        hub.switchToHost(hostIds[(iter + 1) % hostIds.size], currentSurface = "surf")
                        if (iter % 5 == 0) {
                            hub.onSlotDisconnected(id)
                        }
                        if (iter % 11 == 0) {
                            hub.closeSlot(id, currentSurface = "surf")
                        }
                    }
                } catch (t: Throwable) {
                    errors.add(t)
                } finally {
                    mutatorsDone.countDown()
                    done.countDown()
                }
            }
        }

        // Background IO readers: sendStandbyKeepalivePings & buildHostSummaries
        repeat(2) {
            pool.execute {
                try {
                    while (!stop.get()) {
                        hub.sendStandbyKeepalivePings(System.nanoTime() / 1000L)
                        hub.buildHostSummaries(emptyList())
                        hub.hasAnyConnectedOrReconnectingSlot()
                    }
                } catch (t: Throwable) {
                    errors.add(t)
                } finally {
                    done.countDown()
                }
            }
        }

        // Tokio-like surface detach & thumbnail queries
        repeat(2) {
            pool.execute {
                try {
                    while (!stop.get()) {
                        hub.detachAllSurfaces()
                        hub.requestDisplayThumbnailsFromAllV06Slots(nowMs = System.currentTimeMillis())
                    }
                } catch (t: Throwable) {
                    errors.add(t)
                } finally {
                    done.countDown()
                }
            }
        }

        assertTrue(mutatorsDone.await(10, java.util.concurrent.TimeUnit.SECONDS))
        stop.set(true)
        assertTrue(done.await(10, java.util.concurrent.TimeUnit.SECONDS))
        pool.shutdownNow()
        assertTrue("Zero concurrency exceptions permitted, got: $errors", errors.isEmpty())
    }

    @Test
    fun foregroundServiceLifecycleStopsOnAuthRejectionOrReconnectExhaustionAndSkipsBackgroundStart() {
        val (hub, _) = createHub()
        val initialSlot = hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro", "macos"), makeActive = true)!!
        // Initial launch CONNECTING (before first connection succeeds) must NOT trigger FGS start
        assertEquals(HostSlotStatus.CONNECTING, initialSlot.status)
        assertFalse(initialSlot.hasConnectedOnce)
        assertFalse(
            "Initial CONNECTING before first connect must not count as active/reconnecting FGS slot",
            hub.hasAnyConnectedOrReconnectingSlot()
        )
        assertEquals(
            VelaSessionService.ForegroundServiceAction.STOP,
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = hub.hasAnyConnectedOrReconnectingSlot(),
                intentionalDisconnect = false,
                activityDestroyedOrFinishing = false,
                isForegroundEligible = true,
                serviceAlreadyRunning = false
            )
        )

        // Pre-HelloAck initial HANDSHAKING also must NOT trigger FGS start yet
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接")
        assertEquals(HostSlotStatus.HANDSHAKING, initialSlot.status)
        assertFalse(hub.hasAnyConnectedOrReconnectingSlot())

        // Once HelloAck succeeds, hasAnyConnectedOrReconnectingSlot becomes true
        hub.onSlotHelloAcked("mac-1")
        assertTrue(initialSlot.hasConnectedOnce)
        assertTrue(hub.hasAnyConnectedOrReconnectingSlot())

        // Backgrounded Activity without running FGS MUST skip startForegroundService
        assertEquals(
            VelaSessionService.ForegroundServiceAction.SKIP_BACKGROUND,
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = hub.hasAnyConnectedOrReconnectingSlot(),
                intentionalDisconnect = false,
                activityDestroyedOrFinishing = false,
                isForegroundEligible = false,
                serviceAlreadyRunning = false
            )
        )

        // Reconciling in onResume() (foreground-eligible) starts/updates FGS
        assertEquals(
            VelaSessionService.ForegroundServiceAction.START_OR_UPDATE,
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = hub.hasAnyConnectedOrReconnectingSlot(),
                intentionalDisconnect = false,
                activityDestroyedOrFinishing = false,
                isForegroundEligible = true,
                serviceAlreadyRunning = false
            )
        )

        // Auth rejection disconnects the only slot -> zero connected/reconnecting -> MUST stop FGS & clear connectedAddr
        hub.onSlotDisconnected("mac-1", authRejected = true, statusText = "配对验证失败")
        assertEquals("", hub.getSlot("mac-1")!!.connectedAddr)
        assertFalse(hub.hasAnyConnectedOrReconnectingSlot())
        assertEquals(
            VelaSessionService.ForegroundServiceAction.STOP,
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = hub.hasAnyConnectedOrReconnectingSlot(),
                intentionalDisconnect = false,
                activityDestroyedOrFinishing = false,
                isForegroundEligible = true,
                serviceAlreadyRunning = true
            )
        )

        // Reconnecting (or CONNECTING/HANDSHAKING after prior connect) keeps FGS eligible, exhaustion stops it
        hub.getSlot("mac-1")!!.status = HostSlotStatus.RECONNECTING
        assertTrue(hub.hasAnyConnectedOrReconnectingSlot())
        hub.getSlot("mac-1")!!.status = HostSlotStatus.CONNECTING
        assertTrue(hub.hasAnyConnectedOrReconnectingSlot())
        hub.getSlot("mac-1")!!.status = HostSlotStatus.HANDSHAKING
        assertTrue(hub.hasAnyConnectedOrReconnectingSlot())
        hub.getSlot("mac-1")!!.status = HostSlotStatus.DISCONNECTED
        hub.getSlot("mac-1")!!.reconnectExhausted = true
        assertFalse(hub.hasAnyConnectedOrReconnectingSlot())
        assertEquals(
            VelaSessionService.ForegroundServiceAction.STOP,
            VelaSessionService.decideForegroundServiceAction(
                hasConnectedOrReconnectingSlot = hub.hasAnyConnectedOrReconnectingSlot(),
                intentionalDisconnect = false,
                activityDestroyedOrFinishing = false,
                isForegroundEligible = true,
                serviceAlreadyRunning = true
            )
        )

        // start() followed by stop() before AMS delivers onStartCommand must detect stale start and self-stop
        val gen1 = VelaSessionService.recordStartGenerationForTest()
        assertFalse("Active start generation must stay running", VelaSessionService.shouldStopAfterStartCommand(gen1))
        VelaSessionService.recordStopGenerationForTest()
        assertTrue(
            "stop() racing before onStartCommand(gen1) must trigger immediate foreground stop",
            VelaSessionService.shouldStopAfterStartCommand(gen1)
        )
        // Subsequent fresh start(gen3) stays running while pre-stop stale gen1 still stops itself
        val gen3 = VelaSessionService.recordStartGenerationForTest()
        assertTrue("Pre-stop stale intent must still be rejected", VelaSessionService.shouldStopAfterStartCommand(gen1))
        assertFalse("Fresh post-stop start must stay running", VelaSessionService.shouldStopAfterStartCommand(gen3))
        // Normal update start(gen4) without stop must not tear down gen3
        val gen4 = VelaSessionService.recordStartGenerationForTest()
        assertFalse(VelaSessionService.shouldStopAfterStartCommand(gen3))
        assertFalse(VelaSessionService.shouldStopAfterStartCommand(gen4))
        VelaSessionService.recordStopGenerationForTest()

        // Locked warm-standby Mac reconciles showRfbUnlockUi = true on switch
        assertTrue(app.vela.android.shouldShowRfbUnlockUiForSlot("macos", remoteLocked = true, screenSharingAvailable = true))
        assertFalse(app.vela.android.shouldShowRfbUnlockUiForSlot("macos", remoteLocked = false, screenSharingAvailable = true))
        assertFalse(app.vela.android.shouldShowRfbUnlockUiForSlot("windows", remoteLocked = true, screenSharingAvailable = true))
    }

    @Test
    fun disconnectWhileLockedClearsRemoteLockedAndPausedStandbyResumeResetsHasFirstFrame() {
        val (hub, _) = createHub()
        val surface = "surface-main"

        val mac = hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro", "macos"), makeActive = true)!!
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("mac-1")
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "virtual"))
        mac.hasFirstFrame = true
        mac.remoteLocked = true

        val win = hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = false)!!
        hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("win-1")
        hub.onHostDisplaysUpdate("win-1", v06Displays(activeId = "virtual"))
        win.hasFirstFrame = true
        assertTrue("Standby v0.6 slot must be video-paused", win.videoPausedByStandby)

        // Switching to paused standby Windows slot MUST reset target.hasFirstFrame so continuity overlay
        // covers >1200ms cold capture/IDR startup without flashing a black SurfaceView!
        val switchRes = hub.switchToHost("win-1", currentSurface = surface)!!
        assertTrue(switchRes.switched)
        assertTrue(switchRes.resumedFromPausedStandby)
        assertFalse("Resumed paused standby slot must reset hasFirstFrame", win.hasFirstFrame)

        // Disconnecting / 401 while locked MUST clear remoteLocked on the slot
        win.remoteLocked = true
        hub.onSlotDisconnected("win-1", authRejected = true, statusText = "401 unauthorized")
        assertFalse("onSlotDisconnected must clear remoteLocked", win.remoteLocked)
        assertTrue(win.authRejected)
        assertTrue(win.reconnectExhausted)
    }

    @Test
    fun standbyReconnectMustLeaveHelloAsFirstControlMessage() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        // 1. Connect active host A and standby host B with persistent user preferences
        hub.openOrGetSlot(HostSessionSpec("host-a", "Mac Studio", "macos"), makeActive = true)
        hub.onSlotConnected("host-a", "192.168.1.10:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("host-a")
        hub.onHostDisplaysUpdate("host-a", v06Displays(activeId = "virtual"))

        val slotB = hub.openOrGetSlot(
            HostSessionSpec("host-b", "Windows PC", "windows", preferredDisplayTarget = "primary"),
            initialAudioEnabled = false,
            makeActive = false
        )!!
        hub.onSlotConnected("host-b", "192.168.1.20:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("host-b")
        val firstDisplays = hub.onHostDisplaysUpdate("host-b", v06Displays(activeId = "virtual"))
        assertNotNull(firstDisplays)
        assertTrue(firstDisplays!!.pausedForStandby)
        assertTrue(slotB.supportsV06Controls)
        assertTrue(slotB.videoPausedByStandby)
        assertTrue(slotB.helloAcked)

        // 2. Standby host B disconnects: per-connection negotiated flags MUST reset while
        //    persistent user host preferences (preferredDisplayTarget, audioEnabled, hasConnectedOnce) stay intact.
        hub.onSlotDisconnected("host-b")
        assertFalse(slotB.supportsV06Controls)
        assertFalse(slotB.helloAcked)
        assertFalse(slotB.videoPausedByStandby)
        assertFalse(slotB.isConnected)
        assertEquals(HostSlotStatus.DISCONNECTED, slotB.status)
        assertEquals("primary", slotB.spec.preferredDisplayTarget)
        assertFalse(slotB.audioEnabled)
        assertTrue(slotB.hasConnectedOnce)

        // 3. Standby host B reconnects at transport layer: MUST remain un-acked & emit ZERO control
        //    messages before `Hello` is sent on Stream 0!
        val trB = transports["host-b"]!!
        trB.events.clear()
        slotB.connectGeneration += 1
        assertFalse(
            hub.onSlotConnected(
                hostId = "host-b",
                remoteAddr = "192.168.1.20:47890",
                connectedLabel = "已自动重连",
                currentSurface = surface,
                connectGeneration = slotB.connectGeneration
            )
        )
        assertFalse("Standby slot must not be helloAcked before HelloAck", slotB.helloAcked)
        assertFalse("Standby slot must not be isConnected before HelloAck", slotB.isConnected)
        assertEquals(HostSlotStatus.HANDSHAKING, slotB.status)
        assertTrue(
            "Zero control packets may be sent before Hello on standby reconnect, got=${trB.events}",
            trB.events.isEmpty()
        )

        // 4. After HelloAck + v0.6 HostDisplaysUpdate, standby pause and preferred display apply cleanly
        val ackRes = hub.onSlotHelloAcked("host-b", connectGeneration = slotB.connectGeneration)
        assertNotNull(ackRes)
        assertFalse(ackRes!!.isActiveSlot)
        assertTrue(slotB.helloAcked)
        assertTrue(slotB.isConnected)
        assertEquals(HostSlotStatus.WARM_STANDBY, slotB.status)
        assertTrue("No video_paused before new connection advertises v0.6", trB.events.isEmpty())

        val secondDisplays = hub.onHostDisplaysUpdate("host-b", v06Displays(activeId = "virtual"))
        assertNotNull(secondDisplays)
        assertTrue(secondDisplays!!.pausedForStandby)
        assertEquals("primary", secondDisplays.autoSwitchedTarget)
        assertEquals(listOf("display_target:primary", "video_paused:true"), trB.events)
    }

    @Test
    fun preHelloAckHandshakingKeepsIsConnectedFalseAndRejectsStaleGenerations() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        val slot = hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro", "macos"), makeActive = true)!!
        slot.connectGeneration = 1

        // Transport connected: HANDSHAKING allows pre-attaching surface for frame #0 IDR,
        // but isConnected MUST stay false and ZERO control packets may be sent before HelloAck.
        assertTrue(
            hub.onSlotConnected(
                hostId = "mac-1",
                remoteAddr = "192.168.1.10:47890",
                connectedLabel = "已连接 · 局域网直连",
                currentSurface = surface,
                attachSurfaceIfActive = true,
                connectGeneration = 1
            )
        )
        val tr = transports["mac-1"]!!
        assertEquals(HostSlotStatus.HANDSHAKING, slot.status)
        assertTrue(slot.isTransportConnected)
        assertTrue(slot.canAttachSurface)
        assertFalse(slot.helloAcked)
        assertFalse(slot.isConnected)
        assertEquals(listOf("attach:$surface"), tr.events)

        // Pre-HelloAck capabilities/displays must not emit AudioControl or DisplayTargetControl
        tr.events.clear()
        hub.onHostCapabilities("mac-1", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "primary"))
        assertTrue("No wire control messages allowed prior to HelloAck", tr.events.isEmpty())

        // Stale generation HelloAck / disconnect must be ignored
        assertNull(hub.onSlotHelloAcked("mac-1", connectGeneration = 0))
        assertNull(hub.onSlotDisconnected("mac-1", authRejected = true, connectGeneration = 0))
        assertFalse(slot.isConnected)
        assertEquals(HostSlotStatus.HANDSHAKING, slot.status)

        // Auth rejection before HelloAck disconnects cleanly and NEVER flips isConnected to true
        val rejected = hub.onSlotDisconnected("mac-1", authRejected = true, statusText = "配对被拒绝", connectGeneration = 1)
        assertNotNull(rejected)
        assertFalse(slot.isConnected)
        assertFalse(slot.helloAcked)
        assertFalse(slot.isTransportConnected)
        assertTrue(slot.authRejected)
        assertEquals(HostSlotStatus.DISCONNECTED, slot.status)
        assertNull(tr.attachedSurface)
    }

    @Test
    fun summariesCarryStandbyV06DisplaysAndCrossHostDisplayJumpOrdersWireBeforeResume() {
        val (hub, transports) = createHub()
        val surface = "surface-main"
        val portrait = VirtualDisplayOrientationSpec(isPortrait = true, pixelWidth = 1260, pixelHeight = 2800, scale = 3)
        val landscape = VirtualDisplayOrientationSpec(isPortrait = false, pixelWidth = 2800, pixelHeight = 1260, scale = 3)

        // 1. Connect Mac v0.6 on "primary" (with portrait virtual spec synced earlier)
        hub.openOrGetSlot(
            HostSessionSpec("mac-1", "MacBook Pro", "macos", preferredDisplayTarget = "primary"),
            initialAudioEnabled = true,
            makeActive = true
        )
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("mac-1")
        hub.recordSyncedVirtualSpec("mac-1", portrait)
        hub.onHostCapabilities("mac-1", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "primary"))

        // 2. Connect legacy v0.5 Windows and switch to it -> Mac enters WARM_STANDBY
        hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = true)
        hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface)
        hub.onSlotHelloAcked("win-1")
        hub.onHostCapabilities("win-1", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = false)

        // Summaries MUST keep Mac's 3 live displays while Windows is active
        val summaries = hub.buildHostSummaries(emptyList())
        assertEquals(2, summaries.size)
        assertEquals("win-1", summaries[0].hostId)
        assertTrue(summaries[0].displays.isEmpty())
        assertEquals("mac-1", summaries[1].hostId)
        assertEquals(HostSlotStatus.WARM_STANDBY, summaries[1].status)
        assertTrue(summaries[1].supportsV06Controls)
        assertEquals(listOf("virtual", "primary", "physical:2"), summaries[1].displays.map { it.id })

        // 3. 1-step cross-host jump from Windows directly to Mac's "virtual" while phone is Landscape:
        //    MUST attach surface -> SetOrientation(landscape) -> DisplayTargetControl(virtual) -> VideoStreamControl(false) -> AudioControl(true)
        val macTr = transports["mac-1"]!!
        macTr.events.clear()
        val jumpToVirtual = hub.switchToHost(
            targetHostId = "mac-1",
            currentSurface = surface,
            targetDisplayId = "virtual",
            desiredVirtualSpec = landscape,
            orientationLocked = false
        )
        assertNotNull(jumpToVirtual)
        assertTrue(jumpToVirtual!!.switched)
        assertEquals("virtual", jumpToVirtual.switchedDisplayTarget)
        assertEquals("virtual", hub.getSlot("mac-1")!!.activeDisplayId)
        assertEquals(
            listOf(
                "attach:$surface",
                "orientation:landscape:2800x1260@3x",
                "display_target:virtual",
                "video_paused:false",
                "audio:true"
            ),
            macTr.events
        )

        // 4. Switch to Windows and jump back to Mac's SAME display ("virtual"):
        //    MUST take warm-resume IDR fast path with ZERO redundant DisplayTargetControl
        hub.switchToHost("win-1", currentSurface = surface)
        macTr.events.clear()
        val jumpSameDisplay = hub.switchToHost(
            targetHostId = "mac-1",
            currentSurface = surface,
            targetDisplayId = "virtual",
            desiredVirtualSpec = landscape,
            orientationLocked = false
        )
        assertNotNull(jumpSameDisplay)
        assertTrue(jumpSameDisplay!!.switched)
        assertNull(jumpSameDisplay.switchedDisplayTarget)
        assertEquals(
            listOf("attach:$surface", "video_paused:false", "audio:true"),
            macTr.events
        )

        // 5. Disconnect standby Mac -> summaries must immediately clear stale displays
        hub.switchToHost("win-1", currentSurface = surface)
        hub.onSlotDisconnected("mac-1")
        val afterDisconnect = hub.buildHostSummaries(emptyList())
        val macSummary = afterDisconnect.first { it.hostId == "mac-1" }
        assertEquals(HostSlotStatus.DISCONNECTED, macSummary.status)
        assertTrue(macSummary.displays.isEmpty())
    }

    @Test
    fun inboundTrafficLivenessRefreshKeepsLockScreenAliveAndRejectsStaleGeneration() {
        val (hub, _) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = true)!!
        slot.connectGeneration = 2
        hub.onSlotConnected("win-1", "100.64.0.10:47890", "已连接", currentSurface = null)
        hub.onSlotHelloAcked("win-1", connectGeneration = 2)

        val startedAtMs = 10_000L
        // Stale generation-1 traffic must NEVER refresh generation-2 liveness.
        assertFalse(slot.recordInboundTraffic(generation = 1, nowMs = 15_000L))
        assertEquals(0L, slot.lastInboundTrafficAtMs)

        // Active-generation StillFrame / Cursor / Audio traffic keeps watchdog HEALTHY past 9.5s even with zero Pongs.
        assertTrue(slot.recordInboundTraffic(generation = 2, nowMs = 14_000L))
        assertTrue(slot.recordInboundTraffic(generation = 2, nowMs = 18_000L))
        assertEquals(18_000L, slot.lastInboundTrafficAtMs)
        // Out-of-order older timestamp never regresses lastInboundTrafficAtMs.
        assertTrue(slot.recordInboundTraffic(generation = 2, nowMs = 16_000L))
        assertEquals(18_000L, slot.lastInboundTrafficAtMs)

        val lastAliveAt21s = maxOf(slot.lastPongAtMs, slot.lastInboundTrafficAtMs, startedAtMs)
        assertEquals(
            LivenessCheckResult.HEALTHY,
            ConnectionLivenessWatchdog.evaluate(
                nowMs = 21_000L,
                lastAliveAtMs = lastAliveAt21s,
                isConnected = slot.isConnected,
                isForeground = true
            )
        )

        // Intentional disconnect rejects liveness updates; prolonged silence still triggers DEAD_RECONNECT.
        slot.intentionalDisconnect = true
        assertFalse(slot.recordInboundTraffic(generation = 2, nowMs = 27_000L))
        slot.intentionalDisconnect = false
        assertEquals(
            LivenessCheckResult.DEAD_RECONNECT,
            ConnectionLivenessWatchdog.evaluate(
                nowMs = 28_000L,
                lastAliveAtMs = maxOf(slot.lastPongAtMs, slot.lastInboundTrafficAtMs, startedAtMs),
                isConnected = slot.isConnected,
                isForeground = true
            )
        )
    }

    @Test
    fun activityBackgroundPausesActiveHostVideoAndResumesWithKeyframeOnForeground() {
        val (hub, transports) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "Windows PC", "windows"), makeActive = true)!!
        hub.onSlotConnected("win", "192.168.1.10:47890", "Direct", currentSurface = "surf-1", attachSurfaceIfActive = true)
        hub.onSlotHelloAcked("win", currentSurface = "surf-1", attachSurfaceIfActive = true)
        hub.onHostDisplaysUpdate("win", v06Displays(activeId = "virtual"))
        val tr = transports["win"]!!
        tr.events.clear()

        // Entering background (onStop) pauses active v0.6 host video stream.
        assertTrue(hub.setActivityInBackground(true))
        assertTrue(hub.isActivityInBackground)
        assertTrue(slot.videoPausedByBackground)
        assertFalse(slot.videoPausedByStandby)
        assertEquals(listOf("video_paused:true"), tr.events)

        // Repeated background call is idempotent (no duplicate control packet).
        tr.events.clear()
        assertFalse(hub.setActivityInBackground(true))
        assertTrue(tr.events.isEmpty())

        // Returning to foreground (onStart) resumes video stream and requests a fresh keyframe.
        assertTrue(hub.setActivityInBackground(false))
        assertFalse(hub.isActivityInBackground)
        assertFalse(slot.videoPausedByBackground)
        assertEquals(listOf("video_paused:false", "keyframe"), tr.events)
    }

    @Test
    fun backgroundReconnectNeverAttachesSurfaceAndImmediatelyPausesVideoOnceV06Known() {
        val (hub, transports) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "Windows PC", "windows"), makeActive = true)!!
        hub.setActivityInBackground(true)

        // Reconnect completes while Activity is still stopped / screen-off.
        val attachedOnConnect = hub.onSlotConnected(
            hostId = "win",
            remoteAddr = "10.0.0.5:47890",
            connectedLabel = "5G",
            currentSurface = "surf-bg",
            attachSurfaceIfActive = true
        )
        assertFalse("background reconnect must never pre-attach surface", attachedOnConnect)
        val tr = transports["win"]!!
        assertNull(tr.attachedSurface)

        val ack = hub.onSlotHelloAcked(
            hostId = "win",
            currentSurface = "surf-bg",
            attachSurfaceIfActive = true
        )!!
        assertFalse("background HelloAck must never attach surface", ack.attachedNdkSurface)
        assertNull(tr.attachedSurface)
        // Before HostDisplaysUpdate advertises v0.6 capability, VideoStreamControl is not yet sent.
        assertFalse(slot.videoPausedByBackground)

        // As soon as HostDisplaysUpdate confirms v0.6 capability, hub pauses active video in background!
        hub.onHostDisplaysUpdate("win", v06Displays(activeId = "virtual"))
        assertTrue(slot.videoPausedByBackground)
        assertTrue(
            "background reconnect must send VideoStreamControl(paused=true) upon v0.6 HostDisplaysUpdate",
            tr.events.contains("video_paused:true")
        )

        // When user later wakes screen (onStart), hub cleanly resumes video + requests keyframe.
        tr.events.clear()
        assertTrue(hub.setActivityInBackground(false))
        assertFalse(slot.videoPausedByBackground)
        assertEquals(listOf("video_paused:false", "keyframe"), tr.events)
    }

    @Test
    fun backgroundPauseRemainsOrthogonalToMultiHostWarmStandby() {
        val (hub, transports) = createHub()
        val win = hub.openOrGetSlot(HostSessionSpec("win", "PC", "windows"), makeActive = true)!!
        val mac = hub.openOrGetSlot(HostSessionSpec("mac", "Mac", "macos"), makeActive = false)!!

        hub.onSlotConnected("win", "10.0.0.1:47890", "Direct", currentSurface = "s1")
        hub.onSlotHelloAcked("win")
        hub.onHostDisplaysUpdate("win", v06Displays())

        hub.onSlotConnected("mac", "10.0.0.2:47890", "Direct")
        hub.onSlotHelloAcked("mac")
        hub.onHostDisplaysUpdate("mac", v06Displays())
        assertTrue(mac.videoPausedByStandby)
        assertFalse(mac.videoPausedByBackground)

        // Backgrounding pauses only the active host without touching standby host state.
        transports["mac"]!!.events.clear()
        assertTrue(hub.setActivityInBackground(true))
        assertTrue(win.videoPausedByBackground)
        assertFalse(win.videoPausedByStandby)
        assertTrue(mac.videoPausedByStandby)
        assertTrue(transports["mac"]!!.events.isEmpty())

        // Returning to foreground resumes only active host; standby host remains paused!
        assertTrue(hub.setActivityInBackground(false))
        assertFalse(win.videoPausedByBackground)
        assertTrue(mac.videoPausedByStandby)
        assertTrue(transports["mac"]!!.events.isEmpty())
    }

    @Test
    fun attachSurfaceToActiveRefusesWhileActivityInBackgroundAndReattachesBeforeResume() {
        val (hub, transports) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "PC", "windows"), makeActive = true)!!
        hub.setActivityInBackground(true)

        hub.onSlotConnected("win", "10.0.0.5:47890", "5G", currentSurface = null, attachSurfaceIfActive = false)
        hub.onSlotHelloAcked("win", currentSurface = null, attachSurfaceIfActive = false)
        hub.onHostDisplaysUpdate("win", v06Displays(activeId = "virtual"))
        val tr = transports["win"]!!
        assertTrue(slot.videoPausedByBackground)

        // Direct attachSurfaceToActive MUST refuse while in background.
        assertFalse(
            "attachSurfaceToActive must refuse while Activity is in background",
            hub.attachSurfaceToActive("surf-still-valid")
        )
        assertNull(tr.attachedSurface)
        assertFalse(slot.surfaceAttached)

        // Returning to foreground invokes beforeResumeVideo (binding surface) strictly BEFORE
        // sending VideoStreamControl(paused=false) + RequestKeyframe!
        tr.events.clear()
        val resumed = hub.setActivityInBackground(false) {
            assertTrue(hub.attachSurfaceToActive("surf-still-valid"))
        }
        assertTrue(resumed)
        assertEquals("surf-still-valid", tr.attachedSurface)
        assertTrue(slot.surfaceAttached)
        assertFalse(slot.videoPausedByBackground)
        assertEquals(
            listOf("attach:surf-still-valid", "video_paused:false", "keyframe"),
            tr.events
        )
    }

    @Test
    fun failedForegroundUnpausePreservesVideoPausedByBackgroundForRetry() {
        val (hub, transports) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "PC", "windows"), makeActive = true)!!
        hub.onSlotConnected("win", "10.0.0.5:47890", "5G", currentSurface = "s1")
        hub.onSlotHelloAcked("win")
        hub.onHostDisplaysUpdate("win", v06Displays())
        assertTrue(hub.setActivityInBackground(true))
        assertTrue(slot.videoPausedByBackground)

        // Transient send failure on foreground resume MUST preserve videoPausedByBackground=true
        // so retryWaitingForFrame() knows the host is still paused!
        val tr = transports["win"]!!
        tr.failVideoUnpause = true
        assertFalse(hub.setActivityInBackground(false))
        assertFalse(hub.isActivityInBackground)
        assertTrue(
            "failed VideoStreamControl(paused=false) must preserve videoPausedByBackground=true",
            slot.videoPausedByBackground
        )

        // Once transport recovers, subsequent foreground retry succeeds and clears flag.
        tr.failVideoUnpause = false
        assertTrue(hub.setActivityInBackground(false))
        assertFalse(slot.videoPausedByBackground)
    }

    @Test
    fun activityBackgroundMutesActiveHostAudioAndRestoresOnForegroundPreservingUserPreference() {
        val (hub, transports) = createHub()
        val slot = hub.openOrGetSlot(
            HostSessionSpec("win", "Windows PC", "windows"),
            initialAudioEnabled = true,
            makeActive = true
        )!!
        hub.onSlotConnected("win", "10.0.0.5:47890", "5G", currentSurface = "s1")
        hub.onSlotHelloAcked("win")
        hub.onHostCapabilities("win", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("win", v06Displays())
        val tr = transports["win"]!!
        tr.events.clear()

        // Entering background (onStop) pauses BOTH video and host audio while keeping user's audioEnabled=true.
        assertTrue(hub.setActivityInBackground(true))
        assertTrue(slot.videoPausedByBackground)
        assertTrue(slot.audioMutedByBackground)
        assertTrue("user preference slot.audioEnabled must remain true", slot.audioEnabled)
        assertEquals(listOf("video_paused:true", "audio:false"), tr.events)

        // Repeated onStop is idempotent (no duplicate video/audio control packets).
        tr.events.clear()
        assertFalse(hub.setActivityInBackground(true))
        assertTrue(tr.events.isEmpty())

        // Transient sendAudioControl(true) failure on foreground wake preserves audioMutedByBackground=true.
        tr.failAudioEnable = true
        assertTrue(hub.setActivityInBackground(false))
        assertFalse(slot.videoPausedByBackground)
        assertTrue("failed AudioControl(true) must preserve audioMutedByBackground=true", slot.audioMutedByBackground)
        assertEquals(listOf("video_paused:false", "keyframe"), tr.events)

        // Subsequent foreground retry once transport recovers restores host audio cleanly.
        tr.events.clear()
        tr.failAudioEnable = false
        assertFalse(hub.setActivityInBackground(false))
        assertFalse(slot.audioMutedByBackground)
        assertEquals(listOf("audio:true"), tr.events)

        // When user explicitly mutes audio, background -> foreground MUST preserve user-muted state!
        tr.events.clear()
        assertTrue(hub.setActiveAudioEnabled(false))
        assertFalse(slot.audioEnabled)
        assertFalse(slot.audioMutedByBackground)
        assertEquals(listOf("audio:false"), tr.events)

        tr.events.clear()
        assertTrue(hub.setActivityInBackground(true))
        assertFalse("user-muted host must not set audioMutedByBackground", slot.audioMutedByBackground)
        assertEquals(listOf("video_paused:true"), tr.events)

        tr.events.clear()
        assertTrue(hub.setActivityInBackground(false))
        assertFalse(slot.audioEnabled)
        assertFalse(slot.audioMutedByBackground)
        assertEquals(listOf("video_paused:false", "keyframe"), tr.events)
    }

    @Test
    fun backgroundReconnectSuppressesHostAudioInBothCapabilityOrdersAndRestoresOnWake() {
        // Order 1: HelloAck -> HostCapabilities while stopped in background.
        val (hub1, transports1) = createHub()
        val slot1 = hub1.openOrGetSlot(
            HostSessionSpec("win-1", "Windows PC", "windows"),
            initialAudioEnabled = true,
            makeActive = true
        )!!
        hub1.setActivityInBackground(true)
        hub1.onSlotConnected("win-1", "10.0.0.5:47890", "5G")
        hub1.onSlotHelloAcked("win-1")
        hub1.onHostCapabilities("win-1", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        val tr1 = transports1["win-1"]!!
        assertFalse("background reconnect must NEVER emit AudioControl(true)", tr1.events.contains("audio:true"))
        assertTrue("background reconnect must emit AudioControl(false)", tr1.events.contains("audio:false"))
        assertTrue(slot1.audioMutedByBackground)
        assertTrue(slot1.audioEnabled)

        tr1.events.clear()
        hub1.setActivityInBackground(false)
        assertFalse(slot1.audioMutedByBackground)
        assertEquals(listOf("audio:true"), tr1.events)

        // Order 2: HostCapabilities -> HelloAck while stopped in background.
        val (hub2, transports2) = createHub()
        val slot2 = hub2.openOrGetSlot(
            HostSessionSpec("win-2", "Windows PC 2", "windows"),
            initialAudioEnabled = true,
            makeActive = true
        )!!
        hub2.setActivityInBackground(true)
        hub2.onSlotConnected("win-2", "10.0.0.6:47890", "5G")
        hub2.onHostCapabilities("win-2", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        val tr2 = transports2["win-2"]!!
        assertTrue("must not send AudioControl before HelloAck", tr2.events.isEmpty())
        hub2.onSlotHelloAcked("win-2")
        assertFalse("background HelloAck must NEVER emit AudioControl(true)", tr2.events.contains("audio:true"))
        assertEquals(listOf("audio:false"), tr2.events)
        assertTrue(slot2.audioMutedByBackground)

        tr2.events.clear()
        hub2.setActivityInBackground(false)
        assertFalse(slot2.audioMutedByBackground)
        assertEquals(listOf("audio:true"), tr2.events)

        // User-muted slot reconnecting in background must stay muted on foreground wake.
        val (hub3, transports3) = createHub()
        val slot3 = hub3.openOrGetSlot(
            HostSessionSpec("win-3", "Windows PC 3", "windows"),
            initialAudioEnabled = false,
            makeActive = true
        )!!
        hub3.setActivityInBackground(true)
        hub3.onSlotConnected("win-3", "10.0.0.7:47890", "5G")
        hub3.onSlotHelloAcked("win-3")
        hub3.onHostCapabilities("win-3", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        val tr3 = transports3["win-3"]!!
        assertEquals(listOf("audio:false"), tr3.events)
        assertFalse(slot3.audioMutedByBackground)

        tr3.events.clear()
        hub3.setActivityInBackground(false)
        assertFalse("user-muted slot must NEVER emit AudioControl(true) on wake", tr3.events.contains("audio:true"))
    }

    @Test
    fun switchToHostHonorsUnpauseFailureAndSuppressesAudioWhenSwitchingInBackground() {
        val (hub, transports) = createHub()
        val win = hub.openOrGetSlot(HostSessionSpec("win", "PC", "windows"), initialAudioEnabled = true, makeActive = true)!!
        val mac = hub.openOrGetSlot(HostSessionSpec("mac", "Mac", "macos"), initialAudioEnabled = true, makeActive = false)!!

        hub.onSlotConnected("win", "10.0.0.1:47890", "Direct", currentSurface = "s1")
        hub.onSlotHelloAcked("win")
        hub.onHostCapabilities("win", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("win", v06Displays())

        hub.onSlotConnected("mac", "10.0.0.2:47890", "Direct")
        hub.onSlotHelloAcked("mac")
        hub.onHostCapabilities("mac", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("mac", v06Displays())
        assertTrue(mac.videoPausedByStandby)

        // 1. Failed sendVideoStreamControl(paused=false) during foreground switchToHost MUST preserve
        //    videoPausedByStandby=true and return resumedFromPausedStandby=false (Anti-Regression Law 1).
        val macTr = transports["mac"]!!
        macTr.events.clear()
        macTr.failVideoUnpause = true
        val failedSwitch = hub.switchToHost("mac", currentSurface = "s1")!!
        assertTrue(failedSwitch.switched)
        assertFalse("failed unpause must report resumedFromPausedStandby=false", failedSwitch.resumedFromPausedStandby)
        assertTrue("failed unpause must keep videoPausedByStandby=true for retry", mac.videoPausedByStandby)
        assertFalse("failed unpause must not emit spurious keyframe before unpause succeeds", macTr.events.contains("keyframe"))

        // 2. Entering background while `mac` still had a failed-unpause standby flag transfers
        //    pause ownership to `videoPausedByBackground` (no duplicate pause packet) and mutes
        //    `mac` audio; switching hosts in background keeps both video paused and audio muted.
        macTr.failVideoUnpause = false
        macTr.events.clear()
        assertFalse(
            "mac video was already paused on wire; no duplicate VideoStreamControl(true) should be emitted",
            hub.setActivityInBackground(true)
        )
        assertTrue(mac.videoPausedByBackground)
        assertFalse(mac.videoPausedByStandby)
        assertTrue(mac.audioMutedByBackground)
        assertEquals(listOf("audio:false"), macTr.events)

        val winTr = transports["win"]!!
        winTr.events.clear()
        val bgSwitch = hub.switchToHost("win", currentSurface = "s1")!!
        assertTrue(bgSwitch.switched)
        assertFalse("background switch must never attach surface", bgSwitch.attachedNdkSurface)
        assertFalse("background switch must never resume standby video", bgSwitch.resumedFromPausedStandby)
        assertTrue(win.videoPausedByBackground)
        assertFalse(win.videoPausedByStandby)
        assertTrue(win.audioMutedByBackground)
        assertFalse("background switch must never send VideoStreamControl(paused=false)", winTr.events.contains("video_paused:false"))
        assertFalse("background switch must never send AudioControl(true)", winTr.events.contains("audio:true"))
        assertTrue(winTr.events.contains("audio:false"))

        // 3. Returning to foreground restores BOTH video and audio on the newly active host.
        winTr.events.clear()
        assertTrue(hub.setActivityInBackground(false))
        assertFalse(win.videoPausedByBackground)
        assertFalse(win.audioMutedByBackground)
        assertEquals(listOf("video_paused:false", "keyframe", "audio:true"), winTr.events)
    }

    @Test
    fun backgroundReconnectRacingForegroundReconcilesVideoAndAudioWithoutPermanentStall() {
        val (hub, transports) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "Windows PC", "windows"), makeActive = true)!!
        hub.setActivityInBackground(true)

        hub.onSlotConnected("win", "10.0.0.5:47890", "5G", currentSurface = "s1", attachSurfaceIfActive = true)
        hub.onSlotHelloAcked("win", currentSurface = "s1", attachSurfaceIfActive = true)
        val tr = transports["win"]!!
        tr.events.clear()

        // Race #1: Network thread calls onHostDisplaysUpdate while activityInBackground==true and
        // puts VideoStreamControl(paused=true) on the wire; concurrently UI thread runs onStart()
        // -> setActivityInBackground(false) BEFORE sendVideoStreamControl returns.
        // Without TOCTOU reconciliation, host stays paused forever while videoPausedByBackground=false!
        tr.onSendVideoStreamControl = { paused ->
            if (paused) {
                hub.setActivityInBackground(false)
            }
        }
        hub.onHostDisplaysUpdate("win", v06Displays())
        assertFalse("hub must now be foreground", hub.isActivityInBackground)
        assertFalse("videoPausedByBackground must be cleared after compensating resume", slot.videoPausedByBackground)
        assertEquals(
            "must immediately emit compensating unpause + keyframe after foreground won the race",
            listOf("video_paused:true", "video_paused:false", "keyframe"),
            tr.events
        )

        // Race #2: Re-enter background, then simulate onHostCapabilities sending AudioControl(false)
        // racing with foreground return setActivityInBackground(false).
        hub.setActivityInBackground(true)
        tr.events.clear()
        tr.onSendAudioControl = { enabled ->
            if (!enabled) {
                hub.setActivityInBackground(false)
            }
        }
        hub.onHostCapabilities("win", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        assertFalse(hub.isActivityInBackground)
        assertFalse("audioMutedByBackground must be cleared after compensating audio:true", slot.audioMutedByBackground)
        assertTrue(
            "compensating audio:true must follow the raced audio:false",
            tr.events.indexOf("audio:false") >= 0 &&
                tr.events.lastIndexOf("audio:true") > tr.events.indexOf("audio:false")
        )
    }

    @Test
    fun retryActiveForegroundMediaResumeRecoversFailedVideoAndAudioAndRespectsUserMute() {
        val (hub, transports) = createHub()
        val slot = hub.openOrGetSlot(HostSessionSpec("win", "Windows PC", "windows"), makeActive = true)!!
        hub.onSlotConnected("win", "10.0.0.5:47890", "5G", currentSurface = "s1", attachSurfaceIfActive = true)
        hub.onSlotHelloAcked("win", currentSurface = "s1", attachSurfaceIfActive = true)
        hub.onHostCapabilities("win", "windows", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("win", v06Displays())
        val tr = transports["win"]!!

        // Enter background -> pauses video + mutes host audio.
        assertTrue(hub.setActivityInBackground(true))
        assertTrue(slot.videoPausedByBackground)
        assertTrue(slot.audioMutedByBackground)

        // Return to foreground while BOTH unpause and audio enable transiently fail.
        tr.events.clear()
        tr.failVideoUnpause = true
        tr.failAudioEnable = true
        assertFalse(hub.setActivityInBackground(false))
        assertTrue("failed video unpause preserves flag", slot.videoPausedByBackground)
        assertTrue("failed audio restore preserves flag", slot.audioMutedByBackground)
        assertTrue(tr.events.isEmpty())

        // Wrong hostId / generation is ignored safely.
        tr.failVideoUnpause = false
        tr.failAudioEnable = false
        assertFalse(hub.retryActiveForegroundMediaResume(hostId = "other"))
        assertFalse(hub.retryActiveForegroundMediaResume(hostId = "win", generation = slot.connectGeneration + 1))
        assertTrue(slot.videoPausedByBackground)
        assertTrue(slot.audioMutedByBackground)

        // Matching retry atomically restores BOTH video and audio under hubLock.
        assertTrue(hub.retryActiveForegroundMediaResume(hostId = "win", generation = slot.connectGeneration))
        assertFalse(slot.videoPausedByBackground)
        assertFalse(slot.audioMutedByBackground)
        assertEquals(listOf("video_paused:false", "audio:true"), tr.events)

        // Enabling audio while backgrounded after prior user-mute transfers ownership cleanly so
        // foreground return enables host audio.
        assertTrue(hub.setActiveAudioEnabled(false))
        assertFalse(slot.audioEnabled)
        hub.setActivityInBackground(true)
        tr.events.clear()
        assertTrue(hub.setActiveAudioEnabled(true))
        assertTrue(slot.audioEnabled)
        assertTrue("must record background mute ownership while stopped", slot.audioMutedByBackground)
        assertFalse("must never emit audio:true while backgrounded", tr.events.contains("audio:true"))
        tr.events.clear()
        hub.setActivityInBackground(false)
        assertFalse(slot.audioMutedByBackground)
        assertTrue("foreground return must restore host audio", tr.events.contains("audio:true"))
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
            override fun putStringSet(key: String?, values: MutableSet<String>?) = apply { if (key != null) pending[key] = values }
            override fun putInt(key: String?, value: Int) = apply { if (key != null) pending[key] = value }
            override fun putLong(key: String?, value: Long) = apply { if (key != null) pending[key] = value }
            override fun putFloat(key: String?, value: Float) = apply { if (key != null) pending[key] = value }
            override fun putBoolean(key: String?, value: Boolean) = apply { if (key != null) pending[key] = value }
            override fun remove(key: String?) = apply { if (key != null) pending[key] = REMOVED }
            override fun clear() = apply { clearAll = true }
            override fun commit(): Boolean { apply(); return true }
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
