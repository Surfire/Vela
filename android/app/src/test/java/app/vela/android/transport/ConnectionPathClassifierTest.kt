package app.vela.android.transport

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream

class ConnectionPathClassifierTest {

    @Test
    fun classifiesUsbWiredLanTailscaleP2pDirectRelayAndRemoteHonestly() {
        val usbLabel = ConnectionPathClassifier.classify("usb:wired")
        assertEquals(ConnectionPathKind.USB_WIRED, usbLabel)
        assertEquals("USB 有线直连", usbLabel.label)
        assertTrue(usbLabel.isDirect)

        val usbLoopback = ConnectionPathClassifier.classify("127.0.0.1:47891")
        assertEquals(ConnectionPathKind.USB_WIRED, usbLoopback)
        assertEquals("USB 有线直连", usbLoopback.label)
        assertTrue(usbLoopback.isDirect)
        assertEquals(ConnectionPathKind.USB_WIRED, ConnectionPathClassifier.classify("127.0.0.1:47890"))
        assertEquals(ConnectionPathKind.USB_WIRED, ConnectionPathClassifier.classify("[::1]:47891"))

        val lan = ConnectionPathClassifier.classify("192.168.1.5:47890")
        assertEquals(ConnectionPathKind.LAN_DIRECT, lan)
        assertEquals("局域网直连", lan.label)
        assertTrue(lan.isDirect)

        assertEquals(ConnectionPathKind.LAN_DIRECT, ConnectionPathClassifier.classify("10.0.0.12:47890"))
        assertEquals(ConnectionPathKind.LAN_DIRECT, ConnectionPathClassifier.classify("172.20.10.4:47890"))
        assertEquals(ConnectionPathKind.LAN_DIRECT, ConnectionPathClassifier.classify("169.254.1.9:47890"))

        val ts = ConnectionPathClassifier.classify("100.88.1.2:47890")
        assertEquals(ConnectionPathKind.TAILSCALE_DIRECT, ts)
        assertEquals("Tailscale 直连", ts.label)
        assertTrue(ts.isDirect)
        assertEquals(ConnectionPathKind.TAILSCALE_DIRECT, ConnectionPathClassifier.classify("100.64.0.1:47890"))
        assertEquals(ConnectionPathKind.TAILSCALE_DIRECT, ConnectionPathClassifier.classify("100.127.255.254:47890"))
        assertEquals(ConnectionPathKind.TAILSCALE_DIRECT, ConnectionPathClassifier.classify("[fd7a:115c:a1e0::1]:47890"))

        val p2pDirect = ConnectionPathClassifier.classify("p2p:direct:abc")
        assertEquals(ConnectionPathKind.P2P_DIRECT, p2pDirect)
        assertEquals("P2P 打洞直连", p2pDirect.label)
        assertTrue(p2pDirect.isDirect)

        val p2pRelay = ConnectionPathClassifier.classify("p2p:relay:abc")
        assertEquals(ConnectionPathKind.P2P_RELAY, p2pRelay)
        assertEquals("中继加密连接", p2pRelay.label)
        assertFalse(p2pRelay.isDirect)

        val publicIp = ConnectionPathClassifier.classify("203.0.113.42:47890")
        assertEquals(ConnectionPathKind.REMOTE_DIRECT, publicIp)
        assertEquals("远程直连", publicIp.label)
        assertTrue(publicIp.isDirect)

        // Outside CGNAT 100.64.0.0/10 must not be misclassified as Tailscale
        assertEquals(ConnectionPathKind.REMOTE_DIRECT, ConnectionPathClassifier.classify("100.128.0.1:47890"))

        // Global unicast IPv6 classifies honestly as REMOTE_DIRECT (isDirect = true)
        val globalV6 = ConnectionPathClassifier.classify("[240e:390:1234::1]:47890")
        assertEquals(ConnectionPathKind.REMOTE_DIRECT, globalV6)
        assertTrue(globalV6.isDirect)
    }

    @Test
    fun normalizesGlobalUnicastIpv6AndBracketsHostPortLiterals() {
        assertEquals("240e:390:1234::1", ConnectionPathClassifier.normalizeGlobalUnicastIpv6("240E:390:1234::1"))
        assertEquals("240e:390:1234::1", ConnectionPathClassifier.normalizeGlobalUnicastIpv6("[240e:390:1234::1]"))
        assertEquals("3fff::42", ConnectionPathClassifier.normalizeGlobalUnicastIpv6("3fff::42"))

        assertFalse(ConnectionPathClassifier.isGlobalUnicastIpv6("fe80::1"))
        assertFalse(ConnectionPathClassifier.isGlobalUnicastIpv6("fc00::1"))
        assertFalse(ConnectionPathClassifier.isGlobalUnicastIpv6("fd7a:115c:a1e0::1"))
        assertFalse(ConnectionPathClassifier.isGlobalUnicastIpv6("::1"))
        assertFalse(ConnectionPathClassifier.isGlobalUnicastIpv6("ff02::1"))
        assertFalse(ConnectionPathClassifier.isGlobalUnicastIpv6("240e::1%wlan0"))
        assertFalse(ConnectionPathClassifier.isGlobalUnicastIpv6("192.168.1.10"))

        assertEquals("[240e:390:1234::1]:47890", ConnectionPathClassifier.formatHostPort("240e:390:1234::1", 47890))
        assertEquals("[240e:390:1234::1]:47890", ConnectionPathClassifier.formatHostPort("[240e:390:1234::1]", 47890))
        assertEquals("[240e:390:1234::1]:47899", ConnectionPathClassifier.formatHostPort("[240e:390:1234::1]:47899", 47890))
        assertEquals("192.168.1.10:47890", ConnectionPathClassifier.formatHostPort("192.168.1.10", 47890))
    }

    @Test
    fun fileTransferUtilsSanitizesTraversalAndHashesStream() {
        assertEquals("report.pdf", VelaFileTransferUtils.sanitizeFilename("../../etc/report.pdf"))
        assertEquals("photo.jpg", VelaFileTransferUtils.sanitizeFilename("C:\\Users\\demo\\photo.jpg"))
        assertEquals("vela_file.bin", VelaFileTransferUtils.sanitizeFilename(".."))

        val data = "Vela stream transfer payload".toByteArray(Charsets.UTF_8)
        val out = ByteArrayOutputStream()
        val (size, hash) = VelaFileTransferUtils.copyAndHash(ByteArrayInputStream(data), out)
        assertEquals(data.size.toLong(), size)
        assertEquals(data.toList(), out.toByteArray().toList())
        assertEquals(64, hash.length)
    }
}
