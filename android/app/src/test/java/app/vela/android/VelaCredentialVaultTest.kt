package app.vela.android.security

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VelaCredentialVaultTest {

    @Test
    fun keyAliasNormalizationIsDeterministicAndCaseInsensitive() {
        val fp = "0123456789abcdef".repeat(4)
        val a1 = VelaCredentialVault.keyAliasForHost(fp)
        val a2 = VelaCredentialVault.keyAliasForHost("  ${fp.uppercase()}  ")
        val other = VelaCredentialVault.keyAliasForHost("f".repeat(64))

        assertEquals(a1, a2)
        assertNotEquals(a1, other)
        assertTrue(a1.startsWith("vela_rfb_vault_"))
        assertEquals("vela_rfb_vault_".length + 24, a1.length)
        assertEquals(
            VelaCredentialVault.keyAliasForHost("default"),
            VelaCredentialVault.keyAliasForHost("   ")
        )
    }

    @Test
    fun resolveHostKeyPrefersFingerprintThenAddresses() {
        val fp = "AB".repeat(32)
        assertEquals(
            fp.lowercase(),
            VelaCredentialVault.resolveHostKey(fp, "192.168.1.10", "100.64.0.1", "Studio")
        )
        assertEquals(
            "lan:192.168.1.10",
            VelaCredentialVault.resolveHostKey("", "192.168.1.10", "100.64.0.1", "Studio")
        )
        assertEquals(
            "remote:100.64.0.1",
            VelaCredentialVault.resolveHostKey("", "", "100.64.0.1", "Studio")
        )
        assertEquals(
            "host:studio",
            VelaCredentialVault.resolveHostKey("", "", "", "Studio")
        )
    }

    @Test
    fun envelopeEncodeDecodeRoundTripsAndRejectsInvalidInput() {
        val iv = ByteArray(12) { (it + 1).toByte() }
        val ciphertext = ByteArray(32) { (it * 3 + 7).toByte() }

        val encoded = VelaCredentialVault.encodeEnvelope(iv, ciphertext)
        assertTrue(encoded.startsWith("v1:"))

        val decoded = VelaCredentialVault.decodeEnvelope(encoded)
        assertNotNull(decoded)
        assertArrayEquals(iv, decoded!!.iv)
        assertArrayEquals(ciphertext, decoded.ciphertext)

        // Malformed / wrong version / short IV / short GCM tag rejected
        assertNull(VelaCredentialVault.decodeEnvelope("v2:aaaa:bbbb"))
        assertNull(VelaCredentialVault.decodeEnvelope("not-an-envelope"))
        assertNull(VelaCredentialVault.decodeEnvelope(VelaCredentialVault.encodeEnvelope(ByteArray(4), ByteArray(20))))
        assertNull(VelaCredentialVault.decodeEnvelope(VelaCredentialVault.encodeEnvelope(ByteArray(12), ByteArray(8))))
    }

    @Test
    fun utf8CharByteRoundTripAndZeroWipeHelpersWork() {
        val original = "P@ssw0rd-解锁🔐!".toCharArray()
        val copy = original.copyOf()

        val bytes = VelaCredentialVault.charsToUtf8Bytes(copy)
        val restored = VelaCredentialVault.utf8BytesToChars(bytes)
        assertArrayEquals(original, restored)

        VelaCredentialVault.wipeBytes(bytes)
        assertTrue(bytes.all { it == 0.toByte() })

        VelaCredentialVault.wipeChars(restored)
        assertTrue(restored.all { it == '\u0000' })
    }
}
