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
        val events = ArrayList<String>()
        var attachedSurface: String? = null
        var disconnected = false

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
            events.add("video_paused:$paused")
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
            events.add("audio:$enabled")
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
    fun enforcesMaxFourConcurrentHostsAndSingleActiveSurfaceOwnership() {
        val (hub, transports) = createHub()
        val surface = "surface-main"

        val mac = hub.openOrGetSlot(HostSessionSpec("mac-1", "MacBook Pro", "macos"), makeActive = true)
        assertNotNull(mac)
        assertTrue(hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接", currentSurface = surface))
        hub.onHostCapabilities("mac-1", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "virtual"))

        // Open Windows host in background (warm standby) - must NOT steal active surface
        val win = hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = false)
        assertNotNull(win)
        assertFalse(hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface))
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
        hub.onHostCapabilities("mac-1", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = true)
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "virtual"))

        hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), initialAudioEnabled = true, makeActive = false)
        hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface)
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
        hub.onHostCapabilities("legacy-mac", "macos", audioSupported = true, p2pEndpointId = "", fileTransferSupported = false)

        // Display target request must be refused silently without sending anything on wire
        assertFalse(hub.requestDisplayTarget("legacy-mac", "primary"))
        assertFalse(transports["legacy-mac"]!!.events.any { it.startsWith("display_target:") })

        // Switching away to a second host must detach surface & mute audio, but NEVER send VideoStreamControl
        hub.openOrGetSlot(HostSessionSpec("win-new", "Windows 11", "windows"), makeActive = false)
        hub.onSlotConnected("win-new", "192.168.1.25:47890", "已连接", currentSurface = surface)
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
        hub.onHostDisplaysUpdate("mac-v06", v06Displays(activeId = "virtual"))

        // Connected v0.6 standby slot
        hub.openOrGetSlot(HostSessionSpec("win-v06", "Windows PC", "windows"), makeActive = false)
        hub.onSlotConnected("win-v06", "10.0.0.2:47890", "已连接", currentSurface = surface)
        hub.onHostDisplaysUpdate("win-v06", v06Displays(activeId = "primary"))

        // Connected legacy v0.5 slot (must NOT receive DisplayThumbnailsRequest)
        hub.openOrGetSlot(HostSessionSpec("old-mac", "Legacy Mac", "macos"), makeActive = false)
        hub.onSlotConnected("old-mac", "10.0.0.3:47890", "已连接", currentSurface = surface)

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
    fun displayTargetAutoAppliesMobileDefaultVirtualOrSavedHostPreference() {
        val (hub, transports) = createHub()

        // Host A: no saved preference -> defaults to "virtual" on mobile; host starts on "primary" -> auto-switch!
        hub.openOrGetSlot(
            HostSessionSpec("host-a", "Mac Studio", "macos", preferredDisplayTarget = null),
            makeActive = true
        )
        hub.onSlotConnected("host-a", "10.0.0.10:47890", "已连接")
        val resA = hub.onHostDisplaysUpdate("host-a", v06Displays(activeId = "primary", includeVirtual = true))
        assertEquals("virtual", resA?.autoSwitchedTarget)
        assertEquals(listOf("display_target:virtual"), transports["host-a"]!!.events)

        // Subsequent HostDisplaysUpdate on same connection does NOT re-trigger auto-switch loop
        transports["host-a"]!!.events.clear()
        val resA2 = hub.onHostDisplaysUpdate("host-a", v06Displays(activeId = "virtual", includeVirtual = true))
        assertNull(resA2?.autoSwitchedTarget)
        assertTrue(transports["host-a"]!!.events.isEmpty())

        // Host B: user previously saved "primary"; host boots on "virtual" -> auto-switch to "primary"!
        hub.openOrGetSlot(
            HostSessionSpec("host-b", "Windows PC", "windows", preferredDisplayTarget = "primary"),
            makeActive = false
        )
        hub.onSlotConnected("host-b", "10.0.0.20:47890", "已连接")
        val resB = hub.onHostDisplaysUpdate("host-b", v06Displays(activeId = "virtual", includeVirtual = true))
        assertEquals("primary", resB?.autoSwitchedTarget)
        assertTrue(transports["host-b"]!!.events.contains("display_target:primary"))

        // Host C: virtual display NOT supported -> never sends invalid "virtual" target
        hub.openOrGetSlot(
            HostSessionSpec("host-c", "Headless Win", "windows", preferredDisplayTarget = null),
            makeActive = false
        )
        hub.onSlotConnected("host-c", "10.0.0.30:47890", "已连接")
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
        hub.onHostDisplaysUpdate("mac-1", v06Displays())

        hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = false)
        hub.onSlotConnected("win-1", "10.0.0.2:47890", "已连接", currentSurface = surface)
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
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "virtual"))

        hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = false)
        hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface)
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

        // Once HostDisplaysUpdate arrives post-Hello, standby video is paused cleanly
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

        // Mutator threads: openOrGetSlot, onSlotConnected, switchToHost, onSlotDisconnected, closeSlot
        repeat(2) { workerIdx ->
            pool.execute {
                try {
                    val hostIds = listOf("h-1", "h-2", "h-3", "h-4")
                    repeat(200) { iter ->
                        val id = hostIds[(iter + workerIdx) % hostIds.size]
                        hub.openOrGetSlot(HostSessionSpec(id, "Host $id", "macos"), makeActive = iter % 2 == 0)
                        hub.onSlotConnected(id, "192.168.1.${10 + iter % 20}:47890", "ok", currentSurface = "surf")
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

        // Once connected, hasAnyConnectedOrReconnectingSlot becomes true
        hub.onSlotConnected("mac-1", "192.168.1.10:47890", "已连接")
        initialSlot.hasConnectedOnce = true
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

        // Reconnecting (or CONNECTING after prior connect) keeps FGS eligible, exhaustion stops it
        hub.getSlot("mac-1")!!.status = HostSlotStatus.RECONNECTING
        assertTrue(hub.hasAnyConnectedOrReconnectingSlot())
        hub.getSlot("mac-1")!!.status = HostSlotStatus.CONNECTING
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
        hub.onHostDisplaysUpdate("mac-1", v06Displays(activeId = "virtual"))
        mac.hasFirstFrame = true
        mac.remoteLocked = true

        val win = hub.openOrGetSlot(HostSessionSpec("win-1", "Windows PC", "windows"), makeActive = false)!!
        hub.onSlotConnected("win-1", "192.168.1.20:47890", "已连接", currentSurface = surface)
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
