package app.vela.android.prefs

import android.content.SharedPreferences
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class VelaAppPrefsTest {

    @Test
    fun remoteAudioEnabledDefaultsToTrueAndPersistsToggle() {
        assertTrue(VelaAppPrefs.DEFAULT_REMOTE_AUDIO_ENABLED)

        val prefs = InMemorySharedPreferences()
        assertTrue("Fresh install should default remote audio to ON", VelaAppPrefs.isRemoteAudioEnabled(prefs))

        VelaAppPrefs.setRemoteAudioEnabled(prefs, false)
        assertFalse(VelaAppPrefs.isRemoteAudioEnabled(prefs))

        VelaAppPrefs.setRemoteAudioEnabled(prefs, true)
        assertTrue(VelaAppPrefs.isRemoteAudioEnabled(prefs))
    }

    @Test
    fun clipboardSyncP2pAndCustomRelayDefaultsAndPersistence() {
        assertTrue(VelaAppPrefs.DEFAULT_CLIPBOARD_SYNC_ENABLED)
        assertTrue(VelaAppPrefs.DEFAULT_P2P_ENABLED)
        assertEquals("", VelaAppPrefs.DEFAULT_CUSTOM_RELAY_URL)

        val prefs = InMemorySharedPreferences()
        assertTrue(VelaAppPrefs.isClipboardSyncEnabled(prefs))
        assertTrue(VelaAppPrefs.isP2pEnabled(prefs))
        assertEquals("", VelaAppPrefs.getCustomRelayUrl(prefs))

        VelaAppPrefs.setClipboardSyncEnabled(prefs, false)
        assertFalse(VelaAppPrefs.isClipboardSyncEnabled(prefs))

        VelaAppPrefs.setP2pEnabled(prefs, false)
        assertFalse(VelaAppPrefs.isP2pEnabled(prefs))

        VelaAppPrefs.setCustomRelayUrl(prefs, "  https://relay.vela.example  ")
        assertEquals("https://relay.vela.example", VelaAppPrefs.getCustomRelayUrl(prefs))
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
            override fun putStringSet(key: String?, values: MutableSet<String>?) = apply {
                if (key != null) pending[key] = values
            }
            override fun putInt(key: String?, value: Int) = apply { if (key != null) pending[key] = value }
            override fun putLong(key: String?, value: Long) = apply { if (key != null) pending[key] = value }
            override fun putFloat(key: String?, value: Float) = apply { if (key != null) pending[key] = value }
            override fun putBoolean(key: String?, value: Boolean) = apply { if (key != null) pending[key] = value }
            override fun remove(key: String?) = apply { if (key != null) pending[key] = REMOVED }
            override fun clear() = apply { clearAll = true }

            override fun commit(): Boolean {
                apply()
                return true
            }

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
