package app.vela.android.prefs

import android.content.SharedPreferences
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.util.Locale

class VelaAppLanguagePrefsTest {

    @Test
    fun normalizeAppLanguageHandlesAllSupportedTagsAndFallbacks() {
        assertEquals(VelaAppPrefs.APP_LANGUAGE_SYSTEM, VelaAppPrefs.normalizeAppLanguage(null))
        assertEquals(VelaAppPrefs.APP_LANGUAGE_SYSTEM, VelaAppPrefs.normalizeAppLanguage(""))
        assertEquals(VelaAppPrefs.APP_LANGUAGE_SYSTEM, VelaAppPrefs.normalizeAppLanguage("system"))
        assertEquals(VelaAppPrefs.APP_LANGUAGE_SYSTEM, VelaAppPrefs.normalizeAppLanguage("fr"))

        assertEquals(VelaAppPrefs.APP_LANGUAGE_ENGLISH, VelaAppPrefs.normalizeAppLanguage("en"))
        assertEquals(VelaAppPrefs.APP_LANGUAGE_ENGLISH, VelaAppPrefs.normalizeAppLanguage("en-US"))
        assertEquals(VelaAppPrefs.APP_LANGUAGE_ENGLISH, VelaAppPrefs.normalizeAppLanguage("EN_gb"))

        assertEquals(VelaAppPrefs.APP_LANGUAGE_CHINESE_SIMPLIFIED, VelaAppPrefs.normalizeAppLanguage("zh-Hans"))
        assertEquals(VelaAppPrefs.APP_LANGUAGE_CHINESE_SIMPLIFIED, VelaAppPrefs.normalizeAppLanguage("zh-CN"))
        assertEquals(VelaAppPrefs.APP_LANGUAGE_CHINESE_SIMPLIFIED, VelaAppPrefs.normalizeAppLanguage("zh_Hans_CN"))
        assertEquals(VelaAppPrefs.APP_LANGUAGE_CHINESE_SIMPLIFIED, VelaAppPrefs.normalizeAppLanguage("zh"))
    }

    @Test
    fun appLanguageDefaultsToSystemAndPersistsNormalizedSelection() {
        val prefs = LocalInMemorySharedPreferences()
        assertEquals(VelaAppPrefs.APP_LANGUAGE_SYSTEM, VelaAppPrefs.getAppLanguage(prefs))

        VelaAppPrefs.setAppLanguage(prefs, "en-US")
        assertEquals(VelaAppPrefs.APP_LANGUAGE_ENGLISH, VelaAppPrefs.getAppLanguage(prefs))

        VelaAppPrefs.setAppLanguage(prefs, "zh-CN")
        assertEquals(VelaAppPrefs.APP_LANGUAGE_CHINESE_SIMPLIFIED, VelaAppPrefs.getAppLanguage(prefs))

        VelaAppPrefs.setAppLanguage(prefs, "unsupported")
        assertEquals(VelaAppPrefs.APP_LANGUAGE_SYSTEM, VelaAppPrefs.getAppLanguage(prefs))
    }

    @Test
    fun localeHelperMapsLanguageTagsToPlatformLocales() {
        assertNull(VelaLocaleHelper.toLocale(VelaAppPrefs.APP_LANGUAGE_SYSTEM))
        assertEquals(Locale.ENGLISH, VelaLocaleHelper.toLocale(VelaAppPrefs.APP_LANGUAGE_ENGLISH))
        assertEquals(Locale.SIMPLIFIED_CHINESE, VelaLocaleHelper.toLocale(VelaAppPrefs.APP_LANGUAGE_CHINESE_SIMPLIFIED))
        assertNull(VelaLocaleHelper.toLocale("de-DE"))
    }

    @Test
    fun homePreferencesSnapshotDefaultsAppLanguageToSystem() {
        val snapshot = HomePreferencesSnapshot()
        assertEquals(VelaAppPrefs.APP_LANGUAGE_SYSTEM, snapshot.appLanguage)
    }
}

private class LocalInMemorySharedPreferences : SharedPreferences {
    private val map = LinkedHashMap<String, Any?>()

    override fun getAll(): MutableMap<String, *> = LinkedHashMap(map)
    override fun getString(key: String?, defValue: String?): String? = map[key] as? String ?: defValue
    @Suppress("UNCHECKED_CAST")
    override fun getStringSet(key: String?, defValues: MutableSet<String>?): MutableSet<String>? =
        (map[key] as? Set<String>)?.toMutableSet() ?: defValues
    override fun getInt(key: String?, defValue: Int): Int = map[key] as? Int ?: defValue
    override fun getLong(key: String?, defValue: Long): Long = map[key] as? Long ?: defValue
    override fun getFloat(key: String?, defValue: Float): Float = map[key] as? Float ?: defValue
    override fun getBoolean(key: String?, defValue: Boolean): Boolean = map[key] as? Boolean ?: defValue
    override fun contains(key: String?): Boolean = map.containsKey(key)

    override fun edit(): SharedPreferences.Editor = object : SharedPreferences.Editor {
        private val pending = LinkedHashMap<String, Any?>()
        private var clearAll = false

        override fun putString(key: String?, value: String?) = apply { if (key != null) pending[key] = value }
        override fun putStringSet(key: String?, values: MutableSet<String>?) = apply {
            if (key != null) pending[key] = values?.toSet()
        }
        override fun putInt(key: String?, value: Int) = apply { if (key != null) pending[key] = value }
        override fun putLong(key: String?, value: Long) = apply { if (key != null) pending[key] = value }
        override fun putFloat(key: String?, value: Float) = apply { if (key != null) pending[key] = value }
        override fun putBoolean(key: String?, value: Boolean) = apply { if (key != null) pending[key] = value }
        override fun remove(key: String?) = apply { if (key != null) pending[key] = null }
        override fun clear() = apply { clearAll = true }
        override fun commit(): Boolean {
            apply()
            return true
        }

        override fun apply() {
            if (clearAll) map.clear()
            for ((k, v) in pending) {
                if (v == null) map.remove(k) else map[k] = v
            }
        }
    }

    override fun registerOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) = Unit
    override fun unregisterOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener?) = Unit
}
