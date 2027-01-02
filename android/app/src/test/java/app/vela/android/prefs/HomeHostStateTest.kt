package app.vela.android.prefs

import android.content.SharedPreferences
import app.vela.android.R
import app.vela.android.transport.DiscoveredVelaHost
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HomeHostStateTest {

    private class InMemoryPrefs : SharedPreferences {
        private val map = linkedMapOf<String, Any?>()
        override fun getAll(): MutableMap<String, *> = map
        override fun getString(key: String?, defValue: String?): String? = map[key] as? String ?: defValue
        override fun getStringSet(key: String?, defValues: MutableSet<String>?): MutableSet<String>? = defValues
        override fun getInt(key: String?, defValue: Int): Int = map[key] as? Int ?: defValue
        override fun getLong(key: String?, defValue: Long): Long = map[key] as? Long ?: defValue
        override fun getFloat(key: String?, defValue: Float): Float = map[key] as? Float ?: defValue
        override fun getBoolean(key: String?, defValue: Boolean): Boolean = map[key] as? Boolean ?: defValue
        override fun contains(key: String?): Boolean = map.containsKey(key)
        override fun edit(): SharedPreferences.Editor = object : SharedPreferences.Editor {
            private val pending = linkedMapOf<String, Any?>()
            private val removals = linkedSetOf<String>()
            override fun putString(key: String?, value: String?) = apply {
                if (key != null) { pending[key] = value; removals.remove(key) }
            }
            override fun putStringSet(key: String?, values: MutableSet<String>?) = this
            override fun putInt(key: String?, value: Int) = apply { if (key != null) pending[key] = value }
            override fun putLong(key: String?, value: Long) = apply { if (key != null) pending[key] = value }
            override fun putFloat(key: String?, value: Float) = apply { if (key != null) pending[key] = value }
            override fun putBoolean(key: String?, value: Boolean) = apply { if (key != null) pending[key] = value }
            override fun remove(key: String?) = apply { if (key != null) { removals.add(key); pending.remove(key) } }
            override fun clear() = apply { map.clear() }
            override fun commit(): Boolean { apply(); return true }
            override fun apply() {
                removals.forEach { map.remove(it) }
                map.putAll(pending)
            }
        }
        override fun registerOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) {}
        override fun unregisterOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) {}
    }

    @Test
    fun ordersSavedHostsByMostRecentlyUsedAndFormatsResumeHeadlineWithFallback() {
        val oldest = SavedVelaHost(
            id = "h1",
            name = "Mac Mini",
            lanIp = "192.168.1.10",
            remoteIp = "",
            lastConnectedMs = 1_000L,
            preferredDisplayTarget = null,
            lastDisplayName = ""
        )
        val newest = SavedVelaHost(
            id = "h2",
            name = "MacBook Pro",
            lanIp = "192.168.1.20",
            remoteIp = "",
            lastConnectedMs = 5_000L,
            preferredDisplayTarget = "primary",
            lastDisplayName = "Studio Display"
        )
        val middle = SavedVelaHost(
            id = "h3",
            name = "Windows Workstation",
            lanIp = "192.168.1.30",
            remoteIp = "",
            lastConnectedMs = 3_000L,
            preferredDisplayTarget = "virtual",
            lastDisplayName = ""
        )

        val ordering = HomeHostHierarchy.orderHostsForResume(
            hosts = listOf(oldest, newest, middle),
            explicitSelectedHostId = "h1",
            preferExplicitSelection = false
        )
        assertEquals("h2", ordering.heroHost?.id)
        assertEquals(listOf("h3", "h1"), ordering.remainingHosts.map { it.id })

        // Explicit user selection on Home focuses tapped host while keeping remaining hosts MRU-sorted
        val manualSelection = HomeHostHierarchy.orderHostsForResume(
            hosts = listOf(oldest, newest, middle),
            explicitSelectedHostId = "h1",
            preferExplicitSelection = true
        )
        assertEquals("h1", manualSelection.heroHost?.id)
        assertEquals(listOf("h2", "h3"), manualSelection.remainingHosts.map { it.id })

        // Last display label with explicit display name, preferred target fallback, and unknown fallback
        assertEquals(HomeDisplayLabel.Literal("Studio Display"), HomeHostHierarchy.resolveLastDisplayLabel(newest))
        assertEquals(HomeDisplayLabel.Resource(R.string.common_virtual_display), HomeHostHierarchy.resolveLastDisplayLabel(middle))
        assertEquals(null, HomeHostHierarchy.resolveLastDisplayLabel(oldest))
    }

    @Test
    fun differentiatesOnlineOfflineLockedAndRepairStatesAndNeverTreatsPreviewAsOnlineProof() {
        val fpOnline = "a".repeat(64)
        val onlineHost = SavedVelaHost(
            id = "online",
            name = "Studio Mac",
            lanIp = "192.168.1.20",
            remoteIp = "",
            fingerprint = fpOnline,
            lastDisplayName = "虚拟副屏",
            lastSessionOutcome = HomeHostHierarchy.OUTCOME_OFFLINE // stale offline overridden by live mDNS!
        )
        val offlineHost = SavedVelaHost(
            id = "offline",
            name = "Office PC",
            lanIp = "192.168.1.50",
            remoteIp = "",
            fingerprint = "b".repeat(64),
            lastSessionOutcome = HomeHostHierarchy.OUTCOME_OFFLINE
        )
        val lockedHost = SavedVelaHost(
            id = "locked",
            name = "Desk Mac",
            lanIp = "192.168.1.60",
            remoteIp = "",
            fingerprint = "c".repeat(64),
            lastSessionOutcome = HomeHostHierarchy.OUTCOME_LOCKED
        )
        val repairHost = SavedVelaHost(
            id = "repair",
            name = "Revoked Mac",
            lanIp = "192.168.1.70",
            remoteIp = "",
            fingerprint = "d".repeat(64),
            lastSessionOutcome = HomeHostHierarchy.OUTCOME_AUTH_REJECTED
        )
        val standbyHost = SavedVelaHost(
            id = "standby",
            name = "Remote Mac",
            lanIp = "",
            remoteIp = "100.64.0.10",
            fingerprint = "e".repeat(64),
            lastSessionOutcome = HomeHostHierarchy.OUTCOME_OK
        )

        val discovered = listOf(
            DiscoveredVelaHost(
                serviceName = "StudioMac",
                hostName = "Studio Mac",
                lanIp = "192.168.1.20",
                tailscaleIp = "",
                port = 47890,
                fingerprintPrefix = fpOnline.take(16),
                fullFingerprint = fpOnline,
                hostOs = "macos"
            )
        )

        // Live mDNS discovery marks host ONLINE_LAN with 1-tap resume CTA
        val onlineCard = HomeHostHierarchy.resolveHostCard(onlineHost, discovered, hasCachedPreview = true)
        assertEquals(HomeHostStatus.ONLINE_LAN, onlineCard.status)
        assertEquals(HomeHostPrimaryAction.RESUME_SESSION, onlineCard.primaryAction)
        assertEquals(null, onlineCard.primaryButtonLabelRes)
        assertEquals("Studio Mac", onlineCard.resumeHostName)
        assertEquals(HomeDisplayLabel.Literal("虚拟副屏"), onlineCard.lastDisplayLabel)
        assertEquals(R.string.home_status_online_lan, onlineCard.statusBadgeLabelRes)
        assertTrue(onlineCard.isLiveLanOnline)
        assertEquals(R.string.home_preview_last_screen, onlineCard.previewBadgeLabelRes)

        // Offline host WITH cached preview MUST stay OFFLINE and label historical snapshot honestly
        val offlineCard = HomeHostHierarchy.resolveHostCard(offlineHost, discovered, hasCachedPreview = true)
        assertEquals(HomeHostStatus.OFFLINE, offlineCard.status)
        assertEquals(HomeHostPrimaryAction.RETRY_CONNECT, offlineCard.primaryAction)
        assertEquals(R.string.home_action_retry_connect, offlineCard.primaryButtonLabelRes)
        assertEquals(R.string.home_secondary_check_config, offlineCard.secondaryButtonLabelRes)
        assertFalse(offlineCard.isLiveLanOnline)
        assertEquals(R.string.home_preview_offline, offlineCard.previewBadgeLabelRes)

        // Locked host surfaces distinct unlock action
        val lockedCard = HomeHostHierarchy.resolveHostCard(lockedHost, discovered, hasCachedPreview = true)
        assertEquals(HomeHostStatus.HOST_LOCKED, lockedCard.status)
        assertEquals(HomeHostPrimaryAction.UNLOCK_AND_RESUME, lockedCard.primaryAction)
        assertEquals(R.string.home_action_unlock_resume, lockedCard.primaryButtonLabelRes)
        assertFalse(lockedCard.isLiveLanOnline)

        // Auth-rejected host surfaces distinct QR re-pair action
        val repairCard = HomeHostHierarchy.resolveHostCard(repairHost, discovered, hasCachedPreview = true)
        assertEquals(HomeHostStatus.NEEDS_REPAIR, repairCard.status)
        assertEquals(HomeHostPrimaryAction.REPAIR_QR_SCAN, repairCard.primaryAction)
        assertEquals(R.string.home_action_repair_qr, repairCard.primaryButtonLabelRes)
        assertFalse(repairCard.isLiveLanOnline)

        // Standby paired host without live mDNS NEVER claims live online even when cached preview exists
        val standbyCard = HomeHostHierarchy.resolveHostCard(standbyHost, discovered, hasCachedPreview = true)
        assertEquals(HomeHostStatus.STANDBY_PAIRED, standbyCard.status)
        assertFalse(standbyCard.isLiveLanOnline)
        assertEquals(R.string.home_preview_last_screen, standbyCard.previewBadgeLabelRes)

        assertEquals(R.string.home_discovered_requires_qr, HomeHostHierarchy.DISCOVERED_REQUIRES_QR_LABEL_RES)
    }

    @Test
    fun persistsLastDisplayNameAndOutcomeAndReloadsSessionMutatedPrefsOnResume() {
        val hostPrefs = InMemoryPrefs()
        val (_, saved) = VelaHostStore.upsertHost(
            prefs = hostPrefs,
            name = "M4 Max",
            lanIp = "192.168.1.40",
            remoteIp = "",
            port = 47890,
            fingerprint = "f".repeat(64),
            p2pEndpointId = "",
            hostOs = "macos"
        )
        VelaHostStore.updateHostMetadata(
            prefs = hostPrefs,
            hostId = saved.id,
            lastDisplayName = "Pro Display XDR",
            lastSessionOutcome = HomeHostHierarchy.OUTCOME_LOCKED,
            markConnectedNow = true
        )
        val reloadedHost = VelaHostStore.load(hostPrefs).selectedHost!!
        assertEquals("Pro Display XDR", reloadedHost.lastDisplayName)
        assertEquals(HomeHostHierarchy.OUTCOME_LOCKED, reloadedHost.lastSessionOutcome)
        assertTrue(reloadedHost.lastConnectedMs > 0L)

        // Simulate SessionActivity mutating preferences while Home is paused, then Home reloading on refreshNonce
        val appPrefs = InMemoryPrefs()
        val beforeSession = VelaAppPrefs.loadHomeSnapshot(appPrefs)
        assertFalse(beforeSession.swapCtrlCmdEnabled)
        assertEquals(VelaAppPrefs.DEFAULT_PREFERRED_REFRESH_HZ, beforeSession.preferredRefreshHz)
        assertEquals(VelaAppPrefs.DEFAULT_VIDEO_COLOR_MODE, beforeSession.videoColorMode)
        assertFalse(beforeSession.telemetryHudEnabled)

        VelaAppPrefs.setSwapCtrlCmdEnabled(appPrefs, true)
        VelaAppPrefs.setPreferredRefreshHz(appPrefs, 60)
        VelaAppPrefs.setVideoColorMode(appPrefs, "444")
        VelaAppPrefs.setTelemetryHudEnabled(appPrefs, true)
        VelaAppPrefs.setClientCursorEnabled(appPrefs, false)
        VelaAppPrefs.setRemoteAudioEnabled(appPrefs, false)

        val afterResume = VelaAppPrefs.loadHomeSnapshot(appPrefs)
        assertTrue(afterResume.swapCtrlCmdEnabled)
        assertEquals(60, afterResume.preferredRefreshHz)
        assertEquals("444", afterResume.videoColorMode)
        assertTrue(afterResume.telemetryHudEnabled)
        assertFalse(afterResume.clientCursorEnabled)
        assertFalse(afterResume.remoteAudioEnabled)
    }

    @Test
    fun selfHealsLegacy67CharP2pFingerprintAndProtectsValidTlsPin() {
        val tlsFp = "a1".repeat(32)
        val p2pId = "b2".repeat(32)

        // 1) Legacy corrupted 67-char "p2p<64-hex>" stored in fingerprint heals into p2pEndpointId
        val legacyPrefs = InMemoryPrefs()
        legacyPrefs.edit()
            .putString(
                "hosts_json",
                """[{"id":"legacy-p2p","name":"DESKTOP-WIN","lan_ip":"","remote_ip":"","port":47890,"fingerprint":"p2p$p2pId","p2p_endpoint_id":""}]"""
            )
            .apply()
        val healed = VelaHostStore.load(legacyPrefs).selectedHost!!
        assertEquals("", healed.fingerprint)
        assertEquals(p2pId, healed.p2pEndpointId)

        // 2) updateHostMetadata receiving "p2p:<64-hex>" as verified peer id never overwrites TLS pin
        val hostPrefs = InMemoryPrefs()
        val (_, saved) = VelaHostStore.upsertHost(
            prefs = hostPrefs,
            name = "Work PC",
            lanIp = "192.168.1.99",
            remoteIp = "",
            port = 47890,
            fingerprint = tlsFp,
            p2pEndpointId = "",
            hostOs = "windows"
        )
        VelaHostStore.updateHostMetadata(
            prefs = hostPrefs,
            hostId = saved.id,
            fingerprint = "p2p:$p2pId",
            markConnectedNow = true
        )
        val afterP2pConnect = VelaHostStore.load(hostPrefs).selectedHost!!
        assertEquals(tlsFp, afterP2pConnect.fingerprint)
        assertEquals(p2pId, afterP2pConnect.p2pEndpointId)
    }

    @Test
    fun preConnectionSaveOrPasteNeverPollutesMostRecentlyConnectedOrder() {
        val prefs = InMemoryPrefs()
        val (_, verifiedHost) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "Verified Mac",
            lanIp = "192.168.1.10",
            remoteIp = "",
            port = 47890,
            fingerprint = "1".repeat(64),
            p2pEndpointId = "",
            hostOs = "macos",
            markConnectedNow = false
        )
        // Simulate verified session handshake marking lastConnectedMs
        VelaHostStore.updateHostMetadata(
            prefs = prefs,
            hostId = verifiedHost.id,
            markConnectedNow = true
        )

        // Pre-connection paste/save of a new host that fails to connect MUST keep markConnectedNow = false
        val (snapAfterPreConnect, failedHost) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "Unreachable PC",
            lanIp = "192.168.1.99",
            remoteIp = "",
            port = 47890,
            fingerprint = "2".repeat(64),
            p2pEndpointId = "",
            hostOs = "windows",
            markConnectedNow = false
        )
        assertEquals(0L, failedHost.lastConnectedMs)

        // Returning to Home (preferExplicitSelection = false) MUST keep Verified Mac as Hero!
        val ordering = HomeHostHierarchy.orderHostsForResume(
            hosts = snapAfterPreConnect.hosts,
            explicitSelectedHostId = failedHost.id,
            preferExplicitSelection = false
        )
        assertEquals(verifiedHost.id, ordering.heroHost?.id)
        assertEquals(listOf(failedHost.id), ordering.remainingHosts.map { it.id })
    }
}
