package app.vela.android.prefs

import android.content.SharedPreferences
import app.vela.android.input.ChordedSecondaryRole
import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.GesturePreset
import app.vela.android.input.HardwareGamepadConfig
import app.vela.android.input.ThreeFingerRole
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.ui.NormalizedAnchor
import app.vela.android.ui.VirtualGamepadConfig
import app.vela.android.ui.VirtualGamepadControlId
import app.vela.android.ui.VirtualGamepadGlyphStyle
import app.vela.android.ui.VirtualRightZoneMode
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

        // HDR type detection & API 28-36 display HDR source resolution
        assertEquals(
            false to false,
            VelaHardwareCapabilities.detectHdrTypes(intArrayOf(VelaHardwareCapabilities.HDR_TYPE_DOLBY_VISION))
        )
        assertEquals(
            true to false,
            VelaHardwareCapabilities.detectHdrTypes(intArrayOf(VelaHardwareCapabilities.HDR_TYPE_HDR10))
        )
        assertEquals(
            true to true,
            VelaHardwareCapabilities.detectHdrTypes(
                intArrayOf(VelaHardwareCapabilities.HDR_TYPE_HDR10_PLUS, VelaHardwareCapabilities.HDR_TYPE_HLG)
            )
        )
        // API 28-33 reads Display.hdrCapabilities
        org.junit.Assert.assertArrayEquals(
            intArrayOf(VelaHardwareCapabilities.HDR_TYPE_HDR10),
            VelaHardwareCapabilities.resolveDisplayHdrTypes(
                sdkInt = 33,
                modeSupportedHdrTypes = null,
                legacyHdrCapabilitiesTypes = intArrayOf(VelaHardwareCapabilities.HDR_TYPE_HDR10)
            )
        )
        // API 34-36 prefers Display.Mode.supportedHdrTypes (respecting empty array when HDR is disabled)
        org.junit.Assert.assertArrayEquals(
            intArrayOf(VelaHardwareCapabilities.HDR_TYPE_HDR10, VelaHardwareCapabilities.HDR_TYPE_HLG),
            VelaHardwareCapabilities.resolveDisplayHdrTypes(
                sdkInt = 36,
                modeSupportedHdrTypes = intArrayOf(
                    VelaHardwareCapabilities.HDR_TYPE_HDR10,
                    VelaHardwareCapabilities.HDR_TYPE_HLG
                ),
                legacyHdrCapabilitiesTypes = intArrayOf(VelaHardwareCapabilities.HDR_TYPE_HDR10)
            )
        )
        org.junit.Assert.assertArrayEquals(
            IntArray(0),
            VelaHardwareCapabilities.resolveDisplayHdrTypes(
                sdkInt = 35,
                modeSupportedHdrTypes = IntArray(0),
                legacyHdrCapabilitiesTypes = intArrayOf(VelaHardwareCapabilities.HDR_TYPE_HDR10)
            )
        )

        // ClientCapabilities color advertisement: bt2020 + pq ONLY when supportsHdr10 && supportsHevc10Bit
        val hdr10Capable = VelaHardwareCapabilities(
            maxRefreshHz = 120,
            supportsHevc10Bit = true,
            supportsHevc444 = false,
            supportsStylus = false,
            supportsWideColorGamut = true,
            supportsHdr10 = true
        )
        assertEquals("bt2020", hdr10Capable.preferredColorPrimaries)
        assertEquals("pq", hdr10Capable.preferredColorTransfer)

        // HDR10 panel WITHOUT 10-bit HEVC decoder -> never advertises bt2020/pq
        val hdrPanel8BitOnly = hdr10Capable.copy(supportsHevc10Bit = false)
        assertEquals("display_p3", hdrPanel8BitOnly.preferredColorPrimaries)
        assertEquals("srgb", hdrPanel8BitOnly.preferredColorTransfer)

        // 2017 JmGO projector / non-HDR Android TV with 10-bit HEVC -> advertises bt709 SDR
        val nonHdrProjector = VelaHardwareCapabilities(
            maxRefreshHz = 60,
            supportsHevc10Bit = true,
            supportsHevc444 = false,
            supportsStylus = false,
            supportsWideColorGamut = false,
            supportsHdr10 = false,
            supportsHlg = false
        )
        assertEquals("bt709", nonHdrProjector.preferredColorPrimaries)
        assertEquals("bt709", nonHdrProjector.preferredColorTransfer)

        // HLG-only non-HDR10 display -> stays SDR (never advertises bt2020/pq)
        val hlgOnlyTv = nonHdrProjector.copy(supportsHlg = true)
        assertEquals("bt709", hlgOnlyTv.preferredColorPrimaries)
        assertEquals("bt709", hlgOnlyTv.preferredColorTransfer)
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
    fun touchpadPresetUsesFormFactorDefaultOnFreshInstallAndPreservesMacNativeOnUpgrade() {
        // Fresh phone install (< 600dp) -> ONE_HANDED_CAPSULE (safe on Chinese ROMs)
        val freshPhone = InMemorySharedPreferences()
        assertEquals(
            GesturePreset.ONE_HANDED_CAPSULE,
            VelaAppPrefs.loadTouchpadTuningConfig(freshPhone, smallestWidthDp = 393).preset
        )
        assertEquals(
            GesturePreset.ONE_HANDED_CAPSULE,
            VelaAppPrefs.loadHomeSnapshot(freshPhone, smallestWidthDp = 599).touchpadConfig.preset
        )

        // Fresh install where MainActivity already wrote update-check timestamp & notification prompt
        // BEFORE the first touchpad config load MUST STILL pick the safe form-factor preset!
        val freshWithBootstrapPrefs = InMemorySharedPreferences()
        freshWithBootstrapPrefs.edit()
            .putLong("last_update_check_ms", 1_700_000_000_000L)
            .putBoolean("has_prompted_notifications", true)
            .apply()
        assertEquals(
            GesturePreset.ONE_HANDED_CAPSULE,
            VelaAppPrefs.loadTouchpadTuningConfig(freshWithBootstrapPrefs, smallestWidthDp = 393).preset
        )
        assertEquals(
            GesturePreset.CHORDED_MODIFIER,
            VelaAppPrefs.loadTouchpadTuningConfig(freshWithBootstrapPrefs, smallestWidthDp = 800).preset
        )

        // Fresh install with explicit PackageInfo signal (firstInstallTime == lastUpdateTime -> isAppUpgrade = false)
        // chooses form-factor default AND persists it once so future updates never flip back to MAC_NATIVE.
        val freshPhoneTracked = InMemorySharedPreferences()
        VelaAppPrefs.setRemoteAudioEnabled(freshPhoneTracked, false)
        assertEquals(
            GesturePreset.ONE_HANDED_CAPSULE,
            VelaAppPrefs.loadTouchpadTuningConfig(
                freshPhoneTracked,
                smallestWidthDp = 393,
                isAppUpgrade = false
            ).preset
        )
        // Subsequent app update (isAppUpgrade = true) keeps the persisted ONE_HANDED_CAPSULE!
        assertEquals(
            GesturePreset.ONE_HANDED_CAPSULE,
            VelaAppPrefs.loadTouchpadTuningConfig(
                freshPhoneTracked,
                smallestWidthDp = 393,
                isAppUpgrade = true
            ).preset
        )

        // Fresh tablet/large-foldable install (>= 600dp) -> CHORDED_MODIFIER
        val freshTablet = InMemorySharedPreferences()
        assertEquals(
            GesturePreset.CHORDED_MODIFIER,
            VelaAppPrefs.loadTouchpadTuningConfig(freshTablet, smallestWidthDp = 600, isAppUpgrade = false).preset
        )
        assertEquals(
            GesturePreset.CHORDED_MODIFIER,
            VelaAppPrefs.loadHomeSnapshot(freshTablet, smallestWidthDp = 800, isAppUpgrade = true).touchpadConfig.preset
        )

        // Real in-place upgrade (isAppUpgrade = true without KEY_TOUCHPAD_PRESET) preserves legacy MAC_NATIVE
        val realUpgradePhone = InMemorySharedPreferences()
        assertEquals(
            GesturePreset.MAC_NATIVE,
            VelaAppPrefs.loadTouchpadTuningConfig(
                realUpgradePhone,
                smallestWidthDp = 393,
                isAppUpgrade = true
            ).preset
        )
        val realUpgradeTablet = InMemorySharedPreferences()
        assertEquals(
            GesturePreset.MAC_NATIVE,
            VelaAppPrefs.loadTouchpadTuningConfig(
                realUpgradeTablet,
                smallestWidthDp = 800,
                isAppUpgrade = true
            ).preset
        )

        // Fallback without PackageInfo (isAppUpgrade = null) when legacy user prefs exist -> preserves MAC_NATIVE
        val existingUpgrade = InMemorySharedPreferences()
        VelaAppPrefs.setRemoteAudioEnabled(existingUpgrade, true)
        assertEquals(
            GesturePreset.MAC_NATIVE,
            VelaAppPrefs.loadTouchpadTuningConfig(existingUpgrade, smallestWidthDp = 393).preset
        )
        assertEquals(
            GesturePreset.MAC_NATIVE,
            VelaAppPrefs.loadTouchpadTuningConfig(existingUpgrade, smallestWidthDp = 800).preset
        )

        // Explicit user choice always overrides form-factor default
        VelaAppPrefs.saveTouchpadTuningConfig(
            freshTablet,
            TouchpadTuningConfig(preset = GesturePreset.ONE_HANDED_CAPSULE)
        )
        assertEquals(
            GesturePreset.ONE_HANDED_CAPSULE,
            VelaAppPrefs.loadTouchpadTuningConfig(freshTablet, smallestWidthDp = 800).preset
        )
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

    @Test
    fun gamepadPreferencesDefaultRoundtripAndSanitizeSafely() {
        val prefs = InMemorySharedPreferences()

        // Fresh install defaults
        assertEquals(GamepadEmulationMode.AUTO, VelaAppPrefs.getGamepadEmulationMode(prefs))
        assertEquals(0.08f, VelaAppPrefs.getGamepadStickDeadzone(prefs), 0.0001f)
        assertTrue(VelaAppPrefs.isGamepadSwapNintendoButtonsEnabled(prefs))
        assertTrue(VelaAppPrefs.isGamepadRumbleEnabled(prefs))
        assertEquals(0.85f, VelaAppPrefs.getGamepadRumbleIntensity(prefs), 0.0001f)
        assertTrue(VelaAppPrefs.isGamepadPhoneRumbleFallbackEnabled(prefs))
        assertEquals(VirtualGamepadConfig.DEFAULT, VelaAppPrefs.loadVirtualGamepadConfig(prefs))

        // Valid custom values round-trip cleanly
        VelaAppPrefs.setGamepadEmulationMode(prefs, GamepadEmulationMode.DUALSHOCK_4)
        assertEquals(GamepadEmulationMode.DUALSHOCK_4, VelaAppPrefs.getGamepadEmulationMode(prefs))
        VelaAppPrefs.setGamepadEmulationMode(prefs, GamepadEmulationMode.XBOX_360)
        assertEquals(GamepadEmulationMode.XBOX_360, VelaAppPrefs.getGamepadEmulationMode(prefs))

        VelaAppPrefs.setGamepadStickDeadzone(prefs, 0.12f)
        assertEquals(0.12f, VelaAppPrefs.getGamepadStickDeadzone(prefs), 0.0001f)

        VelaAppPrefs.setGamepadSwapNintendoButtonsEnabled(prefs, false)
        assertFalse(VelaAppPrefs.isGamepadSwapNintendoButtonsEnabled(prefs))

        VelaAppPrefs.setGamepadRumbleEnabled(prefs, false)
        assertFalse(VelaAppPrefs.isGamepadRumbleEnabled(prefs))

        VelaAppPrefs.setGamepadRumbleIntensity(prefs, 0.45f)
        assertEquals(0.45f, VelaAppPrefs.getGamepadRumbleIntensity(prefs), 0.0001f)

        VelaAppPrefs.setGamepadPhoneRumbleFallbackEnabled(prefs, false)
        assertFalse(VelaAppPrefs.isGamepadPhoneRumbleFallbackEnabled(prefs))

        // Out-of-bounds and NaN values clamp safely
        VelaAppPrefs.setGamepadStickDeadzone(prefs, 0.001f)
        assertEquals(HardwareGamepadConfig.MIN_STICK_DEADZONE, VelaAppPrefs.getGamepadStickDeadzone(prefs), 0.0001f)
        VelaAppPrefs.setGamepadStickDeadzone(prefs, 0.99f)
        assertEquals(HardwareGamepadConfig.MAX_STICK_DEADZONE, VelaAppPrefs.getGamepadStickDeadzone(prefs), 0.0001f)
        VelaAppPrefs.setGamepadStickDeadzone(prefs, Float.NaN)
        assertEquals(VelaAppPrefs.DEFAULT_GAMEPAD_STICK_DEADZONE, VelaAppPrefs.getGamepadStickDeadzone(prefs), 0.0001f)

        VelaAppPrefs.setGamepadRumbleIntensity(prefs, -0.5f)
        assertEquals(0.0f, VelaAppPrefs.getGamepadRumbleIntensity(prefs), 0.0001f)
        VelaAppPrefs.setGamepadRumbleIntensity(prefs, 2.5f)
        assertEquals(1.0f, VelaAppPrefs.getGamepadRumbleIntensity(prefs), 0.0001f)
        VelaAppPrefs.setGamepadRumbleIntensity(prefs, Float.POSITIVE_INFINITY)
        assertEquals(VelaAppPrefs.DEFAULT_GAMEPAD_RUMBLE_INTENSITY, VelaAppPrefs.getGamepadRumbleIntensity(prefs), 0.0001f)

        // VirtualGamepadConfig JSON round-trip and corrupt JSON resilience
        val customVpad = VirtualGamepadConfig.DEFAULT
            .copy(
                glyphStyle = VirtualGamepadGlyphStyle.PLAYSTATION,
                rightZoneMode = VirtualRightZoneMode.TWIN_STICK,
                opacity = 0.78f,
                scale = 1.15f,
                lookSensitivity = 1.4f,
                showDpad = false,
                hapticOnPress = false,
                enableThrottleLockToggle = false
            )
            .withUpdatedAnchor(
                isLandscape = true,
                controlId = VirtualGamepadControlId.FACE_CLUSTER,
                anchor = NormalizedAnchor.clamped(0.82f, 0.61f)
            )
        VelaAppPrefs.saveVirtualGamepadConfig(prefs, customVpad)
        assertEquals(customVpad, VelaAppPrefs.loadVirtualGamepadConfig(prefs))

        // Corrupt persisted JSON falls back safely to DEFAULT
        prefs.edit().putString("virtual_gamepad_config", "{not valid json").apply()
        assertEquals(VirtualGamepadConfig.DEFAULT, VelaAppPrefs.loadVirtualGamepadConfig(prefs))
    }

    @Test
    fun virtualDisplayResolutionPrefsDefaultRoundtripAndNormalize() {
        val prefs = InMemorySharedPreferences()

        assertEquals(VirtualDisplayResolutionMode.AUTO, VelaAppPrefs.getVirtualDisplayResolutionMode(prefs))
        assertEquals(
            CustomVirtualDisplayResolution(1920, 1080, 1),
            VelaAppPrefs.getCustomVirtualDisplayResolution(prefs)
        )

        VelaAppPrefs.setVirtualDisplayResolutionMode(prefs, VirtualDisplayResolutionMode.QHD_1440P)
        assertEquals(VirtualDisplayResolutionMode.QHD_1440P, VelaAppPrefs.getVirtualDisplayResolutionMode(prefs))

        VelaAppPrefs.setVirtualDisplayResolutionMode(prefs, VirtualDisplayResolutionMode.CUSTOM)
        assertEquals(VirtualDisplayResolutionMode.CUSTOM, VelaAppPrefs.getVirtualDisplayResolutionMode(prefs))

        VelaAppPrefs.setCustomVirtualDisplayResolution(
            prefs,
            CustomVirtualDisplayResolution(width = 2561, height = 1081, scale = 3)
        )
        assertEquals(
            CustomVirtualDisplayResolution(width = 2560, height = 1080, scale = 2),
            VelaAppPrefs.getCustomVirtualDisplayResolution(prefs)
        )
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
