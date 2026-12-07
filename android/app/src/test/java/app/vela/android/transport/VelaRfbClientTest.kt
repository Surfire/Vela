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
    fun charToKeysymMapsAsciiControlAndUnicodeCleanly() {
        assertEquals('A'.code, VelaRfbClient.charToKeysym('A'))
        assertEquals('!'.code, VelaRfbClient.charToKeysym('!'))
        assertEquals(VelaRfbClient.KEYSYM_RETURN, VelaRfbClient.charToKeysym('\n'))
        assertEquals(VelaRfbClient.KEYSYM_BACKSPACE, VelaRfbClient.charToKeysym('\b'))
        assertEquals(0x0100_4F60, VelaRfbClient.charToKeysym('你'))
        assertNull(VelaRfbClient.charToKeysym('\u0000'))
    }
}
