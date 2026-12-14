package app.vela.android.transport

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class VelaRfbClientTest {
    @Test
    fun buildRfbEndpointsDeduplicatesAndDefaultsPort5900() {
        assertEquals(
            listOf("192.168.1.10:5900", "100.64.10.20:5900"),
            VelaRfbClient.buildRfbEndpoints("192.168.1.10", "100.64.10.20")
        )
        assertEquals(
            listOf("192.168.1.10:5900"),
            VelaRfbClient.buildRfbEndpoints(" 192.168.1.10 ", "192.168.1.10")
        )
        assertEquals(
            emptyList<String>(),
            VelaRfbClient.buildRfbEndpoints("", "  ")
        )
    }

    @Test
    fun buildRfbEndpointsPrioritizesMtlsVerifiedConnectedAddrThenTailscaleThenSavedLan() {
        assertEquals(
            listOf("192.168.1.88:5900", "100.64.10.20:5900", "192.168.1.10:5900"),
            VelaRfbClient.buildRfbEndpoints(
                lanIp = "192.168.1.10",
                remoteIp = "100.64.10.20",
                verifiedConnectedAddr = "192.168.1.88:47890"
            )
        )
        // Deduplicates when verified peer IS the Tailscale IP
        assertEquals(
            listOf("100.64.10.20:5900", "192.168.1.10:5900"),
            VelaRfbClient.buildRfbEndpoints(
                lanIp = "192.168.1.10",
                remoteIp = "100.64.10.20",
                verifiedConnectedAddr = "100.64.10.20:47890"
            )
        )
        // Ignores P2P labels and USB loopback as direct RFB targets; when connected via P2P/relay
        // (outside home LAN), prioritize Tailscale/remote IP before saved LAN IP.
        assertNull(VelaRfbClient.extractVerifiedDirectIp("p2p:direct:node-123"))
        assertNull(VelaRfbClient.extractVerifiedDirectIp("p2p:relay:node-123"))
        assertNull(VelaRfbClient.extractVerifiedDirectIp("127.0.0.1:47890"))
        assertNull(VelaRfbClient.extractVerifiedDirectIp("[::1]:47890"))
        assertEquals(
            listOf("100.64.10.20:5900", "192.168.1.10:5900"),
            VelaRfbClient.buildRfbEndpoints(
                lanIp = "192.168.1.10",
                remoteIp = "100.64.10.20",
                verifiedConnectedAddr = "p2p:direct:node-123"
            )
        )
        assertEquals(
            listOf("100.64.10.20:5900", "192.168.1.10:5900"),
            VelaRfbClient.buildRfbEndpoints(
                lanIp = "192.168.1.10",
                remoteIp = "100.64.10.20",
                verifiedConnectedAddr = "p2p:relay:node-123"
            )
        )
        assertEquals(
            listOf("192.168.1.10:5900", "100.64.10.20:5900"),
            VelaRfbClient.buildRfbEndpoints(
                lanIp = "192.168.1.10",
                remoteIp = "100.64.10.20",
                verifiedConnectedAddr = "127.0.0.1:47890"
            )
        )
    }

    @Test
    fun charToKeysymMapsAsciiControlAndUnicodeCleanly() {
        assertEquals('A'.code, VelaRfbClient.charToKeysym('A'))
        assertEquals('!'.code, VelaRfbClient.charToKeysym('!'))
        assertEquals(VelaRfbClient.KEYSYM_RETURN, VelaRfbClient.charToKeysym('\n'))
        assertEquals(VelaRfbClient.KEYSYM_BACKSPACE, VelaRfbClient.charToKeysym('\b'))
        assertEquals(0x0100_4F60, VelaRfbClient.charToKeysym('你'))
        assertNull(VelaRfbClient.charToKeysym('\u0000'))
    }
}
