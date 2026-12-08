package app.vela.android.security

import android.content.SharedPreferences
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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

    @Test
    fun migratesLanVaultKeyToPinnedFingerprintWithoutOverwritingExisting() {
        val prefs = VaultTestPrefs()
        val lanKey = "lan:192.168.1.42"
        val fpKey = "a".repeat(64)
        val oldAlias = VelaCredentialVault.keyAliasForHost(lanKey)
        val newAlias = VelaCredentialVault.keyAliasForHost(fpKey)

        prefs.edit()
            .putString("blob_$oldAlias", "v1:fakeiv:fakect")
            .putString("user_$oldAlias", "alice")
            .apply()

        assertTrue(VelaCredentialVault.migrateHostKey(prefs, lanKey, fpKey))
        assertEquals("v1:fakeiv:fakect", prefs.getString("blob_$newAlias", null))
        assertEquals("alice", prefs.getString("user_$newAlias", null))
        assertEquals(oldAlias, VelaCredentialVault.resolveKeyStoreAlias(prefs, fpKey))
        assertNull(prefs.getString("blob_$oldAlias", null))

        // Second migration does not clobber existing fingerprint entry
        assertFalse(VelaCredentialVault.migrateHostKey(prefs, "lan:192.168.1.99", fpKey))
    }

    private class VaultTestPrefs : SharedPreferences {
        private val map = LinkedHashMap<String, Any?>()
        override fun getAll(): MutableMap<String, *> = HashMap(map)
        override fun getString(key: String?, defValue: String?): String? = map[key] as? String ?: defValue
        override fun getStringSet(key: String?, defValues: MutableSet<String>?): MutableSet<String>? = defValues
        override fun getInt(key: String?, defValue: Int): Int = defValue
        override fun getLong(key: String?, defValue: Long): Long = defValue
        override fun getFloat(key: String?, defValue: Float): Float = defValue
        override fun getBoolean(key: String?, defValue: Boolean): Boolean = defValue
        override fun contains(key: String?): Boolean = map.containsKey(key)
        override fun edit(): SharedPreferences.Editor = object : SharedPreferences.Editor {
            private val updates = LinkedHashMap<String, Any?>()
            override fun putString(key: String?, value: String?) = apply { if (key != null) updates[key] = value }
            override fun putStringSet(key: String?, values: MutableSet<String>?) = this
            override fun putInt(key: String?, value: Int) = this
            override fun putLong(key: String?, value: Long) = this
            override fun putFloat(key: String?, value: Float) = this
            override fun putBoolean(key: String?, value: Boolean) = this
            override fun remove(key: String?) = apply { if (key != null) updates[key] = null }
            override fun clear() = apply { map.clear() }
            override fun commit(): Boolean { apply(); return true }
            override fun apply() {
                for ((k, v) in updates) {
                    if (v == null) map.remove(k) else map[k] = v
                }
            }
        }
        override fun registerOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) {}
        override fun unregisterOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) {}
    }
}
