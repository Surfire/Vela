package app.vela.android.prefs

import android.content.SharedPreferences
import app.vela.android.input.ChordedSecondaryRole
import app.vela.android.input.GesturePreset
import app.vela.android.input.ThreeFingerRole
import app.vela.android.input.TouchpadTuningConfig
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

    @Test
    fun v03DisplayCursorRefreshAndColorPrefsDefaultsAndRoundtrips() {
        val prefs = InMemorySharedPreferences()

        // Smart defaults on fresh install
        assertEquals(0, VelaAppPrefs.getPreferredRefreshHz(prefs))
        assertEquals("right", VelaAppPrefs.getTabletDisplayPlacement(prefs, isTablet = true))
        assertEquals("corner", VelaAppPrefs.getTabletDisplayPlacement(prefs, isTablet = false))
        assertTrue(VelaAppPrefs.isClientCursorEnabled(prefs))
        assertEquals("auto", VelaAppPrefs.getVideoColorMode(prefs))

        // Refresh rate resolution helper
        assertEquals(120, VelaAppPrefs.resolveTargetRefreshHz(0, 120))
        assertEquals(60, VelaAppPrefs.resolveTargetRefreshHz(0, 60))
        assertEquals(60, VelaAppPrefs.resolveTargetRefreshHz(60, 120))
        assertEquals(120, VelaAppPrefs.resolveTargetRefreshHz(120, 120))
        assertEquals(60, VelaAppPrefs.resolveTargetRefreshHz(120, 60))

        // Roundtrips & normalization
        VelaAppPrefs.setPreferredRefreshHz(prefs, 60)
        assertEquals(60, VelaAppPrefs.getPreferredRefreshHz(prefs))
        VelaAppPrefs.setPreferredRefreshHz(prefs, 120)
        assertEquals(120, VelaAppPrefs.getPreferredRefreshHz(prefs))
        VelaAppPrefs.setPreferredRefreshHz(prefs, 999)
        assertEquals(0, VelaAppPrefs.getPreferredRefreshHz(prefs))

        VelaAppPrefs.setTabletDisplayPlacement(prefs, "left")
        assertEquals("left", VelaAppPrefs.getTabletDisplayPlacement(prefs, isTablet = true))
        assertEquals("left", VelaAppPrefs.getTabletDisplayPlacement(prefs, isTablet = false))
        VelaAppPrefs.setTabletDisplayPlacement(prefs, "corner")
        assertEquals("corner", VelaAppPrefs.getTabletDisplayPlacement(prefs, isTablet = true))
        VelaAppPrefs.setTabletDisplayPlacement(prefs, "invalid")
        assertEquals("right", VelaAppPrefs.getTabletDisplayPlacement(prefs, isTablet = true))

        VelaAppPrefs.setClientCursorEnabled(prefs, false)
        assertFalse(VelaAppPrefs.isClientCursorEnabled(prefs))
        VelaAppPrefs.setClientCursorEnabled(prefs, true)
        assertTrue(VelaAppPrefs.isClientCursorEnabled(prefs))

        VelaAppPrefs.setVideoColorMode(prefs, "10bit_420")
        assertEquals("10bit_420", VelaAppPrefs.getVideoColorMode(prefs))
        VelaAppPrefs.setVideoColorMode(prefs, "444")
        assertEquals("444", VelaAppPrefs.getVideoColorMode(prefs))
        VelaAppPrefs.setVideoColorMode(prefs, "8bit_420")
        assertEquals("8bit_420", VelaAppPrefs.getVideoColorMode(prefs))
        VelaAppPrefs.setVideoColorMode(prefs, "unknown")
        assertEquals("auto", VelaAppPrefs.getVideoColorMode(prefs))

        // Wave 1 preferences: swap Ctrl<->Cmd and auto-accept incoming files default to OFF
        assertFalse(VelaAppPrefs.isSwapCtrlCmdEnabled(prefs))
        VelaAppPrefs.setSwapCtrlCmdEnabled(prefs, true)
        assertTrue(VelaAppPrefs.isSwapCtrlCmdEnabled(prefs))

        assertFalse(VelaAppPrefs.isAutoAcceptFilesEnabled(prefs))
        VelaAppPrefs.setAutoAcceptFilesEnabled(prefs, true)
        assertTrue(VelaAppPrefs.isAutoAcceptFilesEnabled(prefs))
    }

    @Test
    fun hardwareCapabilitiesRefreshRateAndHevcProfileHelpersWork() {
        assertEquals(120, VelaHardwareCapabilities.pickMaxRefreshHz(listOf(60f, 119.88f)))
        assertEquals(120, VelaHardwareCapabilities.pickMaxRefreshHz(listOf(60f, 144f)))
        assertEquals(60, VelaHardwareCapabilities.pickMaxRefreshHz(listOf(60f)))
        assertEquals(60, VelaHardwareCapabilities.pickMaxRefreshHz(emptyList()))

        val (tenBitOnly, chroma444Only) = VelaHardwareCapabilities.detectHevcProfileSupport(
            profiles = intArrayOf(0x02 /* HEVCProfileMain10 */),
            sdkInt = 34
        )
        assertTrue(tenBitOnly)
        assertFalse(chroma444Only)

        val (tenBitAnd444, has444) = VelaHardwareCapabilities.detectHevcProfileSupport(
            profiles = intArrayOf(0x02, VelaHardwareCapabilities.HEVC_PROFILE_MAIN_444),
            sdkInt = 34
        )
        assertTrue(tenBitAnd444)
        assertTrue(has444)
    }

    @Test
    fun touchpadTuningConfigAndNotificationPromptRoundtripAndSanitize() {
        val prefs = InMemorySharedPreferences()

        // Fresh install defaults
        assertEquals(TouchpadTuningConfig.DEFAULT, VelaAppPrefs.loadTouchpadTuningConfig(prefs))
        assertEquals(TouchpadTuningConfig.DEFAULT, VelaAppPrefs.loadHomeSnapshot(prefs).touchpadConfig)
        assertFalse(VelaAppPrefs.hasPromptedNotifications(prefs))

        // Persist custom values across all 9 fields
        val custom = TouchpadTuningConfig(
            preset = GesturePreset.CHORDED_MODIFIER,
            pointerSpeed = 1.6f,
            scrollSpeed = 0.7f,
            naturalScroll = false,
            scrollInertiaEnabled = false,
            dragLockEnabled = false,
            twoFingerBackForwardEnabled = false,
            threeFingerRole = ThreeFingerRole.THREE_FINGER_DRAG,
            chordedSecondaryRole = ChordedSecondaryRole.PRECISION_DRAG
        )
        VelaAppPrefs.saveTouchpadTuningConfig(prefs, custom)
        assertEquals(custom, VelaAppPrefs.loadTouchpadTuningConfig(prefs))
        assertEquals(custom, VelaAppPrefs.loadHomeSnapshot(prefs).touchpadConfig)

        // Out-of-bounds and NaN speeds sanitize cleanly into 0.5..2.0
        VelaAppPrefs.saveTouchpadTuningConfig(
            prefs,
            custom.copy(
                preset = GesturePreset.ONE_HANDED_CAPSULE,
                pointerSpeed = 9.9f,
                scrollSpeed = Float.NaN
            )
        )
        val sanitized = VelaAppPrefs.loadTouchpadTuningConfig(prefs)
        assertEquals(GesturePreset.ONE_HANDED_CAPSULE, sanitized.preset)
        assertEquals(TouchpadTuningConfig.MAX_SPEED, sanitized.pointerSpeed, 0.001f)
        assertEquals(TouchpadTuningConfig.DEFAULT_SPEED, sanitized.scrollSpeed, 0.001f)

        // Notification permission prompt flag persists
        VelaAppPrefs.setHasPromptedNotifications(prefs, true)
        assertTrue(VelaAppPrefs.hasPromptedNotifications(prefs))
        VelaAppPrefs.setHasPromptedNotifications(prefs, false)
        assertFalse(VelaAppPrefs.hasPromptedNotifications(prefs))
    }

    @Test
    fun autoImeLockedSharesSingleSourceOfTruthWithAutoShowKeyboard() {
        val prefs = InMemorySharedPreferences()

        // Default autoShowKeyboard = true -> autoImeLocked = false
        assertTrue(VelaAppPrefs.loadAutoShowKeyboard(prefs))
        assertFalse(!VelaAppPrefs.loadAutoShowKeyboard(prefs))
        assertTrue(VelaAppPrefs.loadHomeSnapshot(prefs).autoShowKeyboard)

        // Locking keyboard from Session Dock persists autoShowKeyboard = false
        val locked = true
        VelaAppPrefs.saveAutoShowKeyboard(prefs, !locked)
        assertFalse(VelaAppPrefs.loadAutoShowKeyboard(prefs))
        assertFalse(VelaAppPrefs.loadHomeSnapshot(prefs).autoShowKeyboard)

        // Unlocking keyboard restores autoShowKeyboard = true
        VelaAppPrefs.saveAutoShowKeyboard(prefs, true)
        assertTrue(VelaAppPrefs.loadAutoShowKeyboard(prefs))
        assertTrue(VelaAppPrefs.loadHomeSnapshot(prefs).autoShowKeyboard)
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
