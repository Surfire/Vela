package app.vela.android.transport

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VelaMdnsDiscoveryTest {

    private fun txtMap(vararg pairs: Pair<String, String>): Map<String, ByteArray?> =
        pairs.associate { (k, v) -> k to v.toByteArray(Charsets.UTF_8) }

    @Test
    fun parsesFullVelaTxtRecord() {
        val fullFp = "0123456789abcdef".repeat(4)
        val attrs = txtMap(
            "v" to "1",
            "fp" to fullFp.take(16),
            "fullfp" to fullFp.uppercase(),
            "lan" to "192.168.1.42",
            "ts" to "100.64.0.12",
            "os" to "macos"
        )

        val host = parseTxtAttributes(
            attrs = attrs,
            fallbackName = "Studio Mac",
            resolvedIp = "192.168.1.99",
            resolvedPort = 47890
        )

        assertNotNull(host)
        assertEquals("Studio Mac", host!!.hostName)
        assertEquals("Studio Mac", host.serviceName)
        assertEquals("192.168.1.42", host.lanIp)
        assertEquals("100.64.0.12", host.tailscaleIp)
        assertEquals(47890, host.port)
        assertEquals(fullFp.take(16), host.fingerprintPrefix)
        assertEquals(fullFp, host.fullFingerprint)
        assertEquals("macos", host.hostOs)
    }

    @Test
    fun fallsBackToResolvedIpAndStripsIpv6Zone() {
        val host = parseTxtAttributes(
            attrs = txtMap("v" to "1"),
            fallbackName = "MacBook Air",
            resolvedIp = "fe80::1%wlan0",
            resolvedPort = 0
        )

        assertNotNull(host)
        assertEquals("fe80::1", host!!.lanIp)
        assertEquals(VelaPairingPayload.DEFAULT_PORT, host.port)
        assertEquals("macos", host.hostOs)
    }

    @Test
    fun rejectsUnsupportedVersionOrMissingAddresses() {
        assertNull(
            parseTxtAttributes(
                attrs = txtMap("v" to "2", "lan" to "192.168.1.10"),
                fallbackName = "Mac",
                resolvedIp = "192.168.1.10",
                resolvedPort = 47890
            )
        )
        assertNull(
            parseTxtAttributes(
                attrs = emptyMap(),
                fallbackName = "Mac",
                resolvedIp = "",
                resolvedPort = 47890
            )
        )
        assertNull(
            parseTxtAttributes(
                attrs = txtMap("lan" to "192.168.1.10"),
                fallbackName = "Mac",
                resolvedIp = "192.168.1.10",
                resolvedPort = 70000
            )
        )
    }

    @Test
    fun matchesSavedFingerprintByFullOr16HexPrefix() {
        val fullFp = "abcdef0123456789".repeat(4)
        val prefixOnlyHost = DiscoveredVelaHost(
            serviceName = "MacBook",
            hostName = "MacBook",
            lanIp = "192.168.1.50",
            tailscaleIp = "",
            port = 47890,
            fingerprintPrefix = fullFp.take(16),
            fullFingerprint = "",
            hostOs = "macos"
        )
        val fullHost = prefixOnlyHost.copy(fullFingerprint = fullFp)

        assertTrue(prefixOnlyHost.matchesSavedFingerprint(fullFp))
        assertTrue(prefixOnlyHost.matchesSavedFingerprint(fullFp.uppercase()))
        assertTrue(fullHost.matchesSavedFingerprint(fullFp.take(16)))
        assertFalse(prefixOnlyHost.matchesSavedFingerprint("1111111111111111".repeat(4)))
        assertFalse(prefixOnlyHost.matchesSavedFingerprint("abcdef"))
    }

    @Test
    fun detectsLanIpChangeOnlyWhenFingerprintMatchesAndIpDiffers() {
        val fullFp = "fedcba9876543210".repeat(4)
        val sameHostNewIp = DiscoveredVelaHost(
            serviceName = "Desk Mac",
            hostName = "Desk Mac",
            lanIp = "192.168.1.88",
            tailscaleIp = "100.64.0.8",
            port = 47890,
            fingerprintPrefix = fullFp.take(16),
            fullFingerprint = fullFp,
            hostOs = "macos"
        )
        val otherHost = sameHostNewIp.copy(
            serviceName = "Other Mac",
            lanIp = "192.168.1.77",
            fingerprintPrefix = "0000000000000000",
            fullFingerprint = "0".repeat(64)
        )

        val refreshed = detectLanIpRefresh(
            savedFingerprint = fullFp,
            currentLanIp = "192.168.1.10",
            discoveredHosts = listOf(otherHost, sameHostNewIp)
        )
        assertEquals(sameHostNewIp, refreshed)

        val unchanged = detectLanIpRefresh(
            savedFingerprint = fullFp,
            currentLanIp = "192.168.1.88",
            discoveredHosts = listOf(sameHostNewIp)
        )
        assertNull(unchanged)

        // Prefix-only mDNS advertisement (16-hex fp without full 64-hex fullfp) MUST be rejected
        val prefixOnlySpoof = sameHostNewIp.copy(
            lanIp = "192.168.1.250",
            fullFingerprint = ""
        )
        assertNull(
            "detectLanIpRefresh must reject 16-hex prefix-only mDNS advertisements",
            detectLanIpRefresh(
                savedFingerprint = fullFp,
                currentLanIp = "192.168.1.10",
                discoveredHosts = listOf(prefixOnlySpoof)
            )
        )
    }

    @Test
    fun ephemeralMdnsLanHintsNeverMutateSavedHostAndParticipateOnlyInDialEndpoints() {
        val fullFp = "fedcba9876543210".repeat(4)
        val spoofedWithFullFp = DiscoveredVelaHost(
            serviceName = "Desk Mac",
            hostName = "Desk Mac",
            lanIp = "192.168.1.99",
            tailscaleIp = "",
            port = 47890,
            fingerprintPrefix = fullFp.take(16),
            fullFingerprint = fullFp,
            hostOs = "windows"
        )
        val saved = app.vela.android.prefs.SavedVelaHost(
            id = "mac-1",
            name = "Desk Mac",
            lanIp = "192.168.1.10",
            remoteIp = "100.64.0.8",
            port = 47890,
            fingerprint = fullFp,
            hostOs = "macos"
        )

        val hints = resolveEphemeralMdnsLanHints(
            savedFingerprint = saved.fingerprint,
            currentLanIp = saved.lanIp,
            port = saved.port,
            discoveredHosts = listOf(spoofedWithFullFp)
        )
        assertEquals(listOf("192.168.1.99:47890"), hints)
        // Saved host metadata remains untouched by unauthenticated mDNS (even with fullfp)
        assertEquals("192.168.1.10", saved.lanIp)
        assertEquals("macos", saved.hostOs)

        val spec = app.vela.android.session.HostSessionSpec.fromSavedHost(saved)
            .copy(ephemeralLanHints = hints)
        assertEquals(
            listOf("192.168.1.10:47890", "192.168.1.99:47890", "100.64.0.8:47890"),
            spec.connectEndpoints
        )

        // Post-mTLS LAN persistence accepts ONLY LAN_DIRECT verified peers
        assertEquals(
            "192.168.1.99",
            app.vela.android.extractVerifiedLanIpForPersistence("192.168.1.99:47890", "192.168.1.10")
        )
        assertNull(app.vela.android.extractVerifiedLanIpForPersistence("192.168.1.10:47890", "192.168.1.10"))
        assertNull(app.vela.android.extractVerifiedLanIpForPersistence("100.64.0.8:47890", "192.168.1.10"))
        assertNull(app.vela.android.extractVerifiedLanIpForPersistence("127.0.0.1:47890", "192.168.1.10"))
        assertNull(app.vela.android.extractVerifiedLanIpForPersistence("p2p:direct:node-xyz", "192.168.1.10"))
    }
}
