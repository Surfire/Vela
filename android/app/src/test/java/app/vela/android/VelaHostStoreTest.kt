package app.vela.android

import android.content.SharedPreferences
import app.vela.android.prefs.VelaHostStore
import org.junit.Assert.*
import org.junit.Test

class VelaHostStoreTest {
    private class MapPrefs : SharedPreferences {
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
            override fun putString(key: String?, value: String?): SharedPreferences.Editor = apply {
                if (key != null) { pending[key] = value; removals.remove(key) }
            }
            override fun putStringSet(key: String?, values: MutableSet<String>?): SharedPreferences.Editor = this
            override fun putInt(key: String?, value: Int): SharedPreferences.Editor = apply { if (key != null) pending[key] = value }
            override fun putLong(key: String?, value: Long): SharedPreferences.Editor = apply { if (key != null) pending[key] = value }
            override fun putFloat(key: String?, value: Float): SharedPreferences.Editor = apply { if (key != null) pending[key] = value }
            override fun putBoolean(key: String?, value: Boolean): SharedPreferences.Editor = apply { if (key != null) pending[key] = value }
            override fun remove(key: String?): SharedPreferences.Editor = apply { if (key != null) { removals.add(key); pending.remove(key) } }
            override fun clear(): SharedPreferences.Editor = apply { map.clear() }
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
    fun migratesLegacySingleHostAndAllowsPairingSecondHostWithoutOverwrite() {
        val prefs = MapPrefs()
        val macFp = "a".repeat(64)
        val winFp = "b".repeat(64)
        prefs.edit()
            .putString("name", "Studio Mac")
            .putString("lan_ip", "192.168.1.10")
            .putString("port", "47890")
            .putString("fingerprint", macFp)
            .apply()

        val initial = VelaHostStore.load(prefs)
        assertEquals(1, initial.hosts.size)
        assertEquals("Studio Mac", initial.selectedHost?.name)

        // Pair a Windows PC with a different fingerprint -> MUST append, NOT overwrite Mac!
        val (afterWin, winHost) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "RTX-Windows",
            lanIp = "192.168.1.62",
            remoteIp = "100.64.0.42",
            port = 47890,
            fingerprint = winFp,
            p2pEndpointId = "p2p-win-1",
            hostOs = "windows"
        )
        assertEquals(2, afterWin.hosts.size)
        assertEquals(winHost.id, afterWin.selectedHostId)
        assertEquals("Windows", winHost.osDisplayLabel)
        assertTrue(afterWin.hosts.any { it.name == "Studio Mac" && it.fingerprint == macFp })
        assertTrue(afterWin.hosts.any { it.name == "RTX-Windows" && it.fingerprint == winFp })

        // Re-scanning Mac updates Mac in-place and selects Mac without duplicating
        val (afterRescanMac, macAgain) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "Studio Mac",
            lanIp = "192.168.1.15",
            remoteIp = "",
            port = 47890,
            fingerprint = macFp,
            p2pEndpointId = "p2p-mac-1",
            hostOs = "macos"
        )
        assertEquals(2, afterRescanMac.hosts.size)
        assertEquals(macAgain.id, afterRescanMac.selectedHostId)
        assertEquals("192.168.1.15", macAgain.lanIp)

        // Deleting one host cleanly falls back selection to the remaining host
        val afterDelete = VelaHostStore.deleteHost(prefs, macAgain.id)
        assertEquals(1, afterDelete.hosts.size)
        assertEquals(winHost.id, afterDelete.selectedHostId)
    }

    @Test
    fun updatesMetadataForSpecificHostOnly() {
        val prefs = MapPrefs()
        val (_, mac) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "MacBook",
            lanIp = "192.168.1.10",
            remoteIp = "",
            port = 47890,
            fingerprint = "1".repeat(64),
            p2pEndpointId = "",
            hostOs = "macos"
        )
        val (_, win) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "WinPC",
            lanIp = "192.168.1.62",
            remoteIp = "",
            port = 47890,
            fingerprint = "2".repeat(64),
            p2pEndpointId = "",
            hostOs = ""
        )

        val updated = VelaHostStore.updateHostMetadata(
            prefs = prefs,
            hostId = win.id,
            p2pEndpointId = "p2p-xyz",
            hostOs = "windows"
        )
        val reloadedMac = updated.hosts.first { it.id == mac.id }
        val reloadedWin = updated.hosts.first { it.id == win.id }
        assertEquals("", reloadedMac.p2pEndpointId)
        assertEquals("macos", reloadedMac.hostOs)
        assertEquals("p2p-xyz", reloadedWin.p2pEndpointId)
        assertEquals("windows", reloadedWin.hostOs)
        assertEquals("Windows", reloadedWin.osDisplayLabel)
        assertEquals("Win", reloadedWin.osShortTag)
        assertEquals("Mac", reloadedMac.osDisplayLabel)
        assertEquals("Mac", reloadedMac.osShortTag)
    }

    @Test
    fun unknownOsWithNeutralHostnameDoesNotMislabelAsMac() {
        val prefs = MapPrefs()
        val (_, neutral) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "WORKSTATION-01",
            lanIp = "192.168.1.62",
            remoteIp = "",
            port = 47890,
            fingerprint = "3".repeat(64),
            p2pEndpointId = "",
            hostOs = ""
        )
        assertEquals("", neutral.normalizedOs)
        assertEquals("电脑", neutral.osDisplayLabel)
        assertEquals("PC", neutral.osShortTag)
    }

    @Test
    fun persistsAndPreservesPairingTokenAcrossManualEdits() {
        val prefs = MapPrefs()
        val fp = "9".repeat(64)
        val (_, created) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "M4 Pro",
            lanIp = "192.168.1.20",
            remoteIp = "",
            port = 47890,
            fingerprint = fp,
            p2pEndpointId = "p2p-m4",
            hostOs = "macos",
            pairingToken = "pair-secret-01"
        )
        assertEquals("pair-secret-01", created.pairingToken)

        // Reloading from prefs must restore pairingToken
        val reloaded = VelaHostStore.load(prefs).selectedHost
        assertEquals("pair-secret-01", reloaded?.pairingToken)

        // Manual edit passing pairingToken = null must preserve existing pairingToken
        val (_, edited) = VelaHostStore.upsertHost(
            prefs = prefs,
            explicitHostId = created.id,
            name = "M4 Pro Desk",
            lanIp = "192.168.1.25",
            remoteIp = "100.64.0.5",
            port = 47890,
            fingerprint = fp,
            p2pEndpointId = "p2p-m4",
            hostOs = "macos",
            pairingToken = null
        )
        assertEquals("pair-secret-01", edited.pairingToken)
        assertEquals("192.168.1.25", edited.lanIp)

        // Explicit clearPairingToken wipes stored token cleanly
        val cleared = VelaHostStore.updateHostMetadata(
            prefs = prefs,
            hostId = created.id,
            clearPairingToken = true
        )
        assertEquals("", cleared.selectedHost?.pairingToken)
    }

    @Test
    fun persistsAndUpdatesGlobalIpv6sFromQrAndLiveDirectEndpoints() {
        val prefs = MapPrefs()
        val fp = "e".repeat(64)
        val (_, created) = VelaHostStore.upsertHost(
            prefs = prefs,
            name = "M4 Max",
            lanIp = "",
            remoteIp = "",
            port = 47890,
            fingerprint = fp,
            p2pEndpointId = "",
            hostOs = "macos",
            ipv6Ip = "240e:390:1234::1"
        )
        assertTrue(created.hasAnyEndpoint)
        assertEquals("240e:390:1234::1", created.ipv6Ip)
        assertEquals(listOf("240e:390:1234::1"), created.globalIpv6s)

        // Reloading from prefs preserves globalIpv6s cleanly
        val reloaded = VelaHostStore.load(prefs).selectedHost!!
        assertEquals(listOf("240e:390:1234::1"), reloaded.globalIpv6s)
        assertEquals("240e:390:1234::1", reloaded.ipv6Ip)

        // Live host_direct_endpoints metadata update persists new LAN, Tailscale, and sanitized global IPv6s
        val updated = VelaHostStore.updateHostMetadata(
            prefs = prefs,
            hostId = created.id,
            lanIp = "192.168.1.86",
            remoteIp = "100.97.36.39",
            globalIpv6s = listOf("240e:390:1234::2", "fe80::1", "fd00::1", "2409:8a1e::9")
        )
        val afterLive = updated.selectedHost!!
        assertEquals("192.168.1.86", afterLive.lanIp)
        assertEquals("100.97.36.39", afterLive.remoteIp)
        assertEquals(listOf("240e:390:1234::2", "2409:8a1e::9"), afterLive.globalIpv6s)
        assertEquals("240e:390:1234::2", afterLive.ipv6Ip)

        // Manual edit passing globalIpv6s = null preserves previously learned globalIpv6s
        val (_, edited) = VelaHostStore.upsertHost(
            prefs = prefs,
            explicitHostId = created.id,
            name = "M4 Max Studio",
            lanIp = "192.168.1.88",
            remoteIp = "100.97.36.39",
            port = 47890,
            fingerprint = fp,
            p2pEndpointId = "",
            hostOs = "macos"
        )
        assertEquals(listOf("240e:390:1234::2", "2409:8a1e::9"), edited.globalIpv6s)
    }
}
