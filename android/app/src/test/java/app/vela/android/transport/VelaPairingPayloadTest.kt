package app.vela.android.transport

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class VelaPairingPayloadTest {

    private val validFpLower = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    private val validFpUpper = validFpLower.uppercase()

    @Test
    fun parsesFullValidQrJson() {
        val raw = """{"v":1,"name":"M4 MacBook Pro","lan":"192.168.1.42","ts":"100.64.12.34","port":47890,"fp":"$validFpUpper"}"""
        val parsed = VelaPairingPayload.parse(raw)
        assertNotNull(parsed)
        assertEquals("M4 MacBook Pro", parsed!!.name)
        assertEquals("192.168.1.42", parsed.lanIp)
        assertEquals("100.64.12.34", parsed.tailscaleIp)
        assertEquals(47890, parsed.port)
        assertEquals(validFpLower, parsed.fingerprint)
        assertEquals("", parsed.p2pEndpointId)
        assertEquals("", parsed.hostOs)
    }

    @Test
    fun parsesExplicitHostOsField() {
        val winRaw = """{"v":1,"name":"DESKTOP-WORK01","lan":"192.168.1.62","ts":"","port":47890,"fp":"$validFpLower","os":"windows"}"""
        val winParsed = VelaPairingPayload.parse(winRaw)
        assertNotNull(winParsed)
        assertEquals("windows", winParsed!!.hostOs)

        val macRaw = """{"v":1,"name":"Studio","lan":"192.168.1.10","port":47890,"os":"macOS"}"""
        val macParsed = VelaPairingPayload.parse(macRaw)
        assertNotNull(macParsed)
        assertEquals("macos", macParsed!!.hostOs)
    }

    @Test
    fun parsesOptionalP2pEndpointIdAndP2pOnlyPayload() {
        val fullWithP2p = """{"v":1,"name":"M4 Mac","lan":"192.168.1.42","ts":"100.64.12.34","port":47890,"fp":"$validFpLower","p2p":"node-iroh-abc123"}"""
        val parsed = VelaPairingPayload.parse(fullWithP2p)
        assertNotNull(parsed)
        assertEquals("node-iroh-abc123", parsed!!.p2pEndpointId)

        val p2pOnly = """{"v":1,"name":"Remote Mac","port":47890,"fp":"$validFpLower","p2p":"node-only-xyz"}"""
        val parsedP2pOnly = VelaPairingPayload.parse(p2pOnly)
        assertNotNull(parsedP2pOnly)
        assertEquals("", parsedP2pOnly!!.lanIp)
        assertEquals("", parsedP2pOnly.tailscaleIp)
        assertEquals("node-only-xyz", parsedP2pOnly.p2pEndpointId)

        // Whitespace inside p2p endpoint id must be rejected
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.42","p2p":"bad id"}"""))
    }

    @Test
    fun parsesLanOnlyWithDefaultPortAndEmptyFingerprint() {
        val raw = """  {"v":1,"name":"Studio Mac","lan":"192.168.31.88","ts":"","fp":""}  """
        val parsed = VelaPairingPayload.parse(raw)
        assertNotNull(parsed)
        assertEquals("Studio Mac", parsed!!.name)
        assertEquals("192.168.31.88", parsed.lanIp)
        assertEquals("", parsed.tailscaleIp)
        assertEquals(VelaPairingPayload.DEFAULT_PORT, parsed.port)
        assertEquals("", parsed.fingerprint)
    }

    @Test
    fun parsesTailscaleOnlyWithCustomPort() {
        val raw = """{"v":1,"name":"Mac mini","ts":"100.100.10.20","port":51234,"fp":"$validFpLower"}"""
        val parsed = VelaPairingPayload.parse(raw)
        assertNotNull(parsed)
        assertEquals("Mac mini", parsed!!.name)
        assertEquals("", parsed.lanIp)
        assertEquals("100.100.10.20", parsed.tailscaleIp)
        assertEquals(51234, parsed.port)
        assertEquals(validFpLower, parsed.fingerprint)
    }

    @Test
    fun rejectsMissingBothIps() {
        assertNull(VelaPairingPayload.parse("""{"v":1,"name":"Mac","lan":"","ts":"   ","port":47890,"fp":""}"""))
        assertNull(VelaPairingPayload.parse("""{"v":1,"name":"Mac","port":47890}"""))
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":null,"ts":null,"port":47890}"""))
    }

    @Test
    fun rejectsInvalidPorts() {
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10","port":0}"""))
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10","port":-1}"""))
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10","port":65536}"""))
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10","port":"47890"}"""))
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10","port":47890.5}"""))
    }

    @Test
    fun rejectsInvalidFingerprints() {
        // Too short
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10","fp":"abcdef"}"""))
        // Too long (65 chars)
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10","fp":"${validFpLower}a"}"""))
        // Non-hex character ('g')
        val badHex = "g" + validFpLower.drop(1)
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10","fp":"$badHex"}"""))
    }

    @Test
    fun rejectsMalformedOrUnsupportedJson() {
        assertNull(VelaPairingPayload.parse(""))
        assertNull(VelaPairingPayload.parse("   "))
        assertNull(VelaPairingPayload.parse("https://example.com/qr"))
        assertNull(VelaPairingPayload.parse("[1,2,3]"))
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10""""))
        assertNull(VelaPairingPayload.parse("""{"v":2,"lan":"192.168.1.10","port":47890}"""))
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.10"} trailing"""))
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":12345}"""))
    }

    @Test
    fun parsesOptionalPairingTokenAndTokenAliasAndRejectsWhitespace() {
        val withPairingToken = """{"v":1,"name":"M4 Mac","lan":"192.168.1.42","port":47890,"fp":"$validFpLower","pairing_token":"tok_abc123XYZ"}"""
        val parsed1 = VelaPairingPayload.parse(withPairingToken)
        assertNotNull(parsed1)
        assertEquals("tok_abc123XYZ", parsed1!!.pairingToken)

        val withShortAlias = """{"v":1,"name":"M4 Mac","lan":"192.168.1.42","port":47890,"token":"short_tok_99"}"""
        val parsed2 = VelaPairingPayload.parse(withShortAlias)
        assertNotNull(parsed2)
        assertEquals("short_tok_99", parsed2!!.pairingToken)

        // Explicit pairing_token takes precedence over token alias
        val withBoth = """{"v":1,"lan":"192.168.1.42","pairing_token":"primary_tok","token":"fallback_tok"}"""
        val parsed3 = VelaPairingPayload.parse(withBoth)
        assertNotNull(parsed3)
        assertEquals("primary_tok", parsed3!!.pairingToken)

        // Whitespace inside pairing token must be rejected
        assertNull(VelaPairingPayload.parse("""{"v":1,"lan":"192.168.1.42","pairing_token":"bad token"}"""))
    }

    @Test
    fun parsesCanonicalVelaDomainHostAndIpsPayload() {
        val canonical = """
            {
              "host": "MacBook-Pro.local",
              "port": 47890,
              "fp": "$validFpUpper",
              "os": "macOS",
              "ips": ["192.168.1.86", "100.97.36.39"],
              "p2p": "node-id-xyz",
              "pairing_token": "0123456789abcdef0123456789abcdef"
            }
        """.trimIndent()
        val parsed = VelaPairingPayload.parse(canonical)
        assertNotNull(parsed)
        assertEquals("MacBook-Pro.local", parsed!!.name)
        assertEquals("192.168.1.86", parsed.lanIp)
        assertEquals("100.97.36.39", parsed.tailscaleIp)
        assertEquals(listOf("192.168.1.86", "100.97.36.39"), parsed.ips)
        assertEquals(47890, parsed.port)
        assertEquals(validFpLower, parsed.fingerprint)
        assertEquals("macos", parsed.hostOs)
        assertEquals("node-id-xyz", parsed.p2pEndpointId)
        assertEquals("0123456789abcdef0123456789abcdef", parsed.pairingToken)

        // Canonical Tailscale-only ips array
        val tsOnly = """{"host":"Mac mini","port":47890,"fp":"","ips":["100.64.12.34"]}"""
        val parsedTs = VelaPairingPayload.parse(tsOnly)
        assertNotNull(parsedTs)
        assertEquals("Mac mini", parsedTs!!.name)
        assertEquals("", parsedTs.lanIp)
        assertEquals("100.64.12.34", parsedTs.tailscaleIp)
        assertEquals(listOf("100.64.12.34"), parsedTs.ips)

        // Canonical P2P-only payload without ips
        val p2pOnly = """{"host":"Remote Mac","port":47890,"fp":"$validFpLower","p2p":"node-only-xyz"}"""
        val parsedP2p = VelaPairingPayload.parse(p2pOnly)
        assertNotNull(parsedP2p)
        assertEquals("Remote Mac", parsedP2p!!.name)
        assertEquals("node-only-xyz", parsedP2p.p2pEndpointId)

        // Hybrid Windows payload carrying both legacy lan/ts and canonical ips + v=1
        val hybridWin = """{"v":1,"name":"DESKTOP-WIN","os":"windows","lan":"192.168.1.62","ts":"100.88.1.2","ips":["192.168.1.62","100.88.1.2"],"port":47890,"fp":"$validFpLower"}"""
        val parsedWin = VelaPairingPayload.parse(hybridWin)
        assertNotNull(parsedWin)
        assertEquals("DESKTOP-WIN", parsedWin!!.name)
        assertEquals("windows", parsedWin.hostOs)
        assertEquals("192.168.1.62", parsedWin.lanIp)
        assertEquals("100.88.1.2", parsedWin.tailscaleIp)
        assertEquals(listOf("192.168.1.62", "100.88.1.2"), parsedWin.ips)
    }

    @Test
    fun rejectsMalformedCanonicalIpsWhitespaceEmptyHostAndBadVersion() {
        // Unsupported versions
        assertNull(VelaPairingPayload.parse("""{"v":0,"host":"Mac","port":47890,"ips":["192.168.1.10"]}"""))
        assertNull(VelaPairingPayload.parse("""{"v":2,"host":"Mac","port":47890,"ips":["192.168.1.10"]}"""))
        assertNull(VelaPairingPayload.parse("""{"v":"1","host":"Mac","port":47890,"ips":["192.168.1.10"]}"""))

        // Explicit blank host without name
        assertNull(VelaPairingPayload.parse("""{"host":"   ","port":47890,"ips":["192.168.1.10"]}"""))
        assertNull(VelaPairingPayload.parse("""{"host":123,"port":47890,"ips":["192.168.1.10"]}"""))

        // Whitespace or non-string entries in ips / non-array ips
        assertNull(VelaPairingPayload.parse("""{"host":"Mac","port":47890,"ips":["192.168.1.1 0"]}"""))
        assertNull(VelaPairingPayload.parse("""{"host":"Mac","port":47890,"ips":["192.168.1.10","100.64.0.1\t2"]}"""))
        assertNull(VelaPairingPayload.parse("""{"host":"Mac","port":47890,"ips":[12345]}"""))
        assertNull(VelaPairingPayload.parse("""{"host":"Mac","port":47890,"ips":"192.168.1.10"}"""))

        // Invalid fp in canonical payload (non-64-hex or embedded whitespace/colons)
        assertNull(VelaPairingPayload.parse("""{"host":"Mac","port":47890,"fp":"zzzz","ips":["192.168.1.10"]}"""))
        assertNull(VelaPairingPayload.parse("""{"host":"Mac","port":47890,"fp":"${validFpLower.take(32)} ${validFpLower.drop(32)}","ips":["192.168.1.10"]}"""))

        // Whitespace in lan, p2p, and pairing_token (including trailing newline)
        assertNull(VelaPairingPayload.parse("""{"v":1,"name":"Mac","lan":"192.168.1.10\n","port":47890,"fp":""}"""))
        assertNull(VelaPairingPayload.parse("""{"host":"Mac","port":47890,"ips":["192.168.1.10"],"p2p":"bad id"}"""))
        assertNull(VelaPairingPayload.parse("""{"host":"Mac","port":47890,"ips":["192.168.1.10"],"pairing_token":"bad tok"}"""))
    }

    @Test
    fun parsesOptionalGlobalIpv6FromCompactQrAndCanonicalIps() {
        val compact = """{"v":1,"name":"M4 Mac","lan":"192.168.1.42","ts":"100.64.12.34","ipv6":"240e:390:1234::42","port":47890,"fp":"$validFpLower"}"""
        val parsed = VelaPairingPayload.parse(compact)
        assertNotNull(parsed)
        assertEquals("240e:390:1234::42", parsed!!.ipv6Ip)
        assertEquals("192.168.1.42", parsed.lanIp)
        assertEquals("100.64.12.34", parsed.tailscaleIp)

        val canonicalWithV6 = """{"host":"Studio","port":47890,"fp":"$validFpLower","ips":["192.168.1.42","240e:390:1234::99","100.64.12.34"]}"""
        val parsedCanonical = VelaPairingPayload.parse(canonicalWithV6)
        assertNotNull(parsedCanonical)
        assertEquals("192.168.1.42", parsedCanonical!!.lanIp)
        assertEquals("240e:390:1234::99", parsedCanonical.ipv6Ip)
        assertEquals("100.64.12.34", parsedCanonical.tailscaleIp)

        // IPv6-only QR payload succeeds; whitespace in ipv6 fails closed
        val v6Only = VelaPairingPayload.parse("""{"v":1,"name":"RemoteMac","ipv6":"240e:390::7","port":47890}""")
        assertNotNull(v6Only)
        assertEquals("240e:390::7", v6Only!!.ipv6Ip)
        assertNull(VelaPairingPayload.parse("""{"v":1,"name":"RemoteMac","ipv6":"240e:390::7 ","port":47890}"""))
    }
}
