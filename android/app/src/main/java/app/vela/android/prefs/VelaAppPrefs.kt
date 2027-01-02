package app.vela.android.prefs

import android.content.Context
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.os.Build
import app.vela.android.input.ChordedSecondaryRole
import app.vela.android.input.GamepadEmulationMode
import app.vela.android.input.GesturePreset
import app.vela.android.input.HardwareGamepadConfig
import app.vela.android.input.ThreeFingerRole
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.transport.UsbTransportMode
import app.vela.android.ui.VirtualGamepadConfig

/**
 * Immutable snapshot of all Home-visible preferences loaded in a single off-main-thread read
 * (and reloaded on resume whenever `refreshNonce` increments so changes made inside
 * `SessionActivity`, such as `swapCtrlCmdEnabled`, stay strictly in sync).
 */
data class HomePreferencesSnapshot(
    val zoomPreset: DisplayZoomPreset = DisplayZoomPreset.STANDARD,
    val defaultDirectTouch: Boolean = false,
    val autoShowKeyboard: Boolean = true,
    val remoteAudioEnabled: Boolean = VelaAppPrefs.DEFAULT_REMOTE_AUDIO_ENABLED,
    val clipboardSyncEnabled: Boolean = VelaAppPrefs.DEFAULT_CLIPBOARD_SYNC_ENABLED,
    val swapCtrlCmdEnabled: Boolean = VelaAppPrefs.DEFAULT_SWAP_CTRL_CMD,
    val autoAcceptFilesEnabled: Boolean = VelaAppPrefs.DEFAULT_AUTO_ACCEPT_FILES,
    val p2pEnabled: Boolean = VelaAppPrefs.DEFAULT_P2P_ENABLED,
    val customRelayUrl: String = VelaAppPrefs.DEFAULT_CUSTOM_RELAY_URL,
    val usbTransportMode: UsbTransportMode = VelaAppPrefs.DEFAULT_USB_TRANSPORT_MODE,
    val updateChannelKey: String = "stable",
    val preferredRefreshHz: Int = VelaAppPrefs.DEFAULT_PREFERRED_REFRESH_HZ,
    val videoColorMode: String = VelaAppPrefs.DEFAULT_VIDEO_COLOR_MODE,
    val clientCursorEnabled: Boolean = VelaAppPrefs.DEFAULT_CLIENT_CURSOR_ENABLED,
    val telemetryHudEnabled: Boolean = VelaAppPrefs.DEFAULT_TELEMETRY_HUD_ENABLED,
    val touchpadConfig: TouchpadTuningConfig = TouchpadTuningConfig()
)

/**
 * Persistent user preferences stored in `"vela_settings"` SharedPreferences.
 */
object VelaAppPrefs {
    private const val PREFS_NAME = "vela_settings"
    private const val KEY_DISPLAY_ZOOM_PRESET = "display_zoom_preset"
    private const val KEY_DEFAULT_DIRECT_TOUCH = "default_direct_touch"
    private const val KEY_AUTO_SHOW_KEYBOARD = "auto_show_keyboard"
    private const val KEY_REMOTE_AUDIO_ENABLED = "remote_audio_enabled"
    private const val KEY_CLIPBOARD_SYNC_ENABLED = "clipboard_sync_enabled"
    private const val KEY_P2P_ENABLED = "p2p_enabled"
    private const val KEY_CUSTOM_RELAY_URL = "custom_relay_url"
    private const val KEY_USB_TRANSPORT_MODE = "usb_transport_mode"
    private const val KEY_UPDATE_CHANNEL = "update_channel"
    private const val KEY_LAST_UPDATE_CHECK_MS = "last_update_check_ms"
    private const val KEY_PREFERRED_REFRESH_HZ = "preferred_refresh_hz"
    private const val KEY_TABLET_DISPLAY_PLACEMENT = "tablet_display_placement"
    private const val KEY_CLIENT_CURSOR_ENABLED = "client_cursor_enabled"
    private const val KEY_VIDEO_COLOR_MODE = "video_color_mode"
    private const val KEY_SWAP_CTRL_CMD = "swap_ctrl_cmd"
    private const val KEY_AUTO_ACCEPT_FILES = "auto_accept_files"
    private const val KEY_TELEMETRY_HUD_ENABLED = "telemetry_hud_enabled"
    private const val KEY_DOCK_HANDLE_PORTRAIT_EDGE = "dock_handle_portrait_edge"
    private const val KEY_DOCK_HANDLE_PORTRAIT_RATIO = "dock_handle_portrait_ratio"
    private const val KEY_DOCK_HANDLE_LANDSCAPE_EDGE = "dock_handle_landscape_edge"
    private const val KEY_DOCK_HANDLE_LANDSCAPE_RATIO = "dock_handle_landscape_ratio"
    private const val KEY_TOUCHPAD_PRESET = "touchpad_preset"
    private const val KEY_TOUCHPAD_POINTER_SPEED = "touchpad_pointer_speed"
    private const val KEY_TOUCHPAD_SCROLL_SPEED = "touchpad_scroll_speed"
    private const val KEY_TOUCHPAD_NATURAL_SCROLL = "touchpad_natural_scroll"
    private const val KEY_TOUCHPAD_SCROLL_INERTIA = "touchpad_scroll_inertia"
    private const val KEY_TOUCHPAD_DRAG_LOCK = "touchpad_drag_lock"
    private const val KEY_TOUCHPAD_TWO_FINGER_BACK_FORWARD = "touchpad_two_finger_back_forward"
    private const val KEY_TOUCHPAD_THREE_FINGER_ROLE = "touchpad_three_finger_role"
    private const val KEY_TOUCHPAD_CHORDED_SECONDARY_ROLE = "touchpad_chorded_secondary_role"
    private const val KEY_HAS_PROMPTED_NOTIFICATIONS = "has_prompted_notifications"
    /**
     * Automatic Home-launch housekeeping keys written before the user ever configures a session.
     * They MUST NOT be mistaken for a legacy upgrade with customized trackpad preferences.
     */
    private val BOOTSTRAP_ONLY_PREF_KEYS: Set<String> = setOf(
        KEY_LAST_UPDATE_CHECK_MS,
        KEY_HAS_PROMPTED_NOTIFICATIONS
    )
    private const val KEY_GAMEPAD_EMULATION_MODE = "gamepad_emulation_mode"
    private const val KEY_GAMEPAD_STICK_DEADZONE = "gamepad_stick_deadzone"
    private const val KEY_GAMEPAD_SWAP_NINTENDO_BUTTONS = "gamepad_swap_nintendo_buttons"
    private const val KEY_GAMEPAD_RUMBLE_ENABLED = "gamepad_rumble_enabled"
    private const val KEY_GAMEPAD_RUMBLE_INTENSITY = "gamepad_rumble_intensity"
    private const val KEY_GAMEPAD_PHONE_RUMBLE_FALLBACK = "gamepad_phone_rumble_fallback"
    private const val KEY_VIRTUAL_GAMEPAD_CONFIG = "virtual_gamepad_config"
    private const val KEY_VIRTUAL_DISPLAY_RESOLUTION_MODE = "virtual_display_resolution_mode"
    private const val KEY_CUSTOM_VIRTUAL_DISPLAY_WIDTH = "custom_virtual_display_width"
    private const val KEY_CUSTOM_VIRTUAL_DISPLAY_HEIGHT = "custom_virtual_display_height"
    private const val KEY_CUSTOM_VIRTUAL_DISPLAY_SCALE = "custom_virtual_display_scale"
    const val DEFAULT_REMOTE_AUDIO_ENABLED: Boolean = true
    const val DEFAULT_CLIPBOARD_SYNC_ENABLED: Boolean = true
    const val DEFAULT_P2P_ENABLED: Boolean = true
    const val DEFAULT_CUSTOM_RELAY_URL: String = ""
    val DEFAULT_USB_TRANSPORT_MODE: UsbTransportMode = UsbTransportMode.AUTO
    const val DEFAULT_PREFERRED_REFRESH_HZ: Int = 0
    const val DEFAULT_TABLET_DISPLAY_PLACEMENT: String = "right"
    const val DEFAULT_PHONE_DISPLAY_PLACEMENT: String = "corner"
    const val DEFAULT_CLIENT_CURSOR_ENABLED: Boolean = true
    const val DEFAULT_VIDEO_COLOR_MODE: String = "auto"
    const val DEFAULT_SWAP_CTRL_CMD: Boolean = false
    const val DEFAULT_AUTO_ACCEPT_FILES: Boolean = false
    const val DEFAULT_TELEMETRY_HUD_ENABLED: Boolean = false
    val DEFAULT_GAMEPAD_EMULATION_MODE: GamepadEmulationMode = GamepadEmulationMode.AUTO
    const val DEFAULT_GAMEPAD_STICK_DEADZONE: Float = HardwareGamepadConfig.DEFAULT_STICK_DEADZONE
    const val DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS: Boolean = true
    const val DEFAULT_GAMEPAD_RUMBLE_ENABLED: Boolean = true
    const val DEFAULT_GAMEPAD_RUMBLE_INTENSITY: Float = 0.85f
    const val DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK: Boolean = true
    val DEFAULT_VIRTUAL_DISPLAY_RESOLUTION_MODE: VirtualDisplayResolutionMode = VirtualDisplayResolutionMode.AUTO
    const val DEFAULT_CUSTOM_VIRTUAL_DISPLAY_WIDTH: Int = CustomVirtualDisplayResolution.DEFAULT_WIDTH
    const val DEFAULT_CUSTOM_VIRTUAL_DISPLAY_HEIGHT: Int = CustomVirtualDisplayResolution.DEFAULT_HEIGHT
    const val DEFAULT_CUSTOM_VIRTUAL_DISPLAY_SCALE: Int = CustomVirtualDisplayResolution.DEFAULT_SCALE
    const val UPDATE_CHECK_INTERVAL_MS: Long = 24L * 60L * 60L * 1000L

    fun loadDisplayZoomPreset(context: Context): DisplayZoomPreset {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return DisplayZoomPreset.fromKey(prefs.getString(KEY_DISPLAY_ZOOM_PRESET, DisplayZoomPreset.STANDARD.key))
    }

    fun saveDisplayZoomPreset(context: Context, preset: DisplayZoomPreset) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_DISPLAY_ZOOM_PRESET, preset.key)
            .apply()
    }

    internal fun getVirtualDisplayResolutionMode(prefs: SharedPreferences): VirtualDisplayResolutionMode =
        VirtualDisplayResolutionMode.fromKey(
            prefs.getString(KEY_VIRTUAL_DISPLAY_RESOLUTION_MODE, DEFAULT_VIRTUAL_DISPLAY_RESOLUTION_MODE.key)
        )

    internal fun setVirtualDisplayResolutionMode(prefs: SharedPreferences, mode: VirtualDisplayResolutionMode) {
        prefs.edit().putString(KEY_VIRTUAL_DISPLAY_RESOLUTION_MODE, mode.key).apply()
    }

    fun getVirtualDisplayResolutionMode(context: Context): VirtualDisplayResolutionMode =
        getVirtualDisplayResolutionMode(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setVirtualDisplayResolutionMode(context: Context, mode: VirtualDisplayResolutionMode) =
        setVirtualDisplayResolutionMode(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), mode)

    internal fun getCustomVirtualDisplayResolution(prefs: SharedPreferences): CustomVirtualDisplayResolution =
        CustomVirtualDisplayResolution(
            width = prefs.getInt(KEY_CUSTOM_VIRTUAL_DISPLAY_WIDTH, DEFAULT_CUSTOM_VIRTUAL_DISPLAY_WIDTH),
            height = prefs.getInt(KEY_CUSTOM_VIRTUAL_DISPLAY_HEIGHT, DEFAULT_CUSTOM_VIRTUAL_DISPLAY_HEIGHT),
            scale = prefs.getInt(KEY_CUSTOM_VIRTUAL_DISPLAY_SCALE, DEFAULT_CUSTOM_VIRTUAL_DISPLAY_SCALE)
        ).normalized()

    internal fun setCustomVirtualDisplayResolution(
        prefs: SharedPreferences,
        resolution: CustomVirtualDisplayResolution
    ) {
        val normalized = resolution.normalized()
        prefs.edit()
            .putInt(KEY_CUSTOM_VIRTUAL_DISPLAY_WIDTH, normalized.width)
            .putInt(KEY_CUSTOM_VIRTUAL_DISPLAY_HEIGHT, normalized.height)
            .putInt(KEY_CUSTOM_VIRTUAL_DISPLAY_SCALE, normalized.scale)
            .apply()
    }

    fun getCustomVirtualDisplayResolution(context: Context): CustomVirtualDisplayResolution =
        getCustomVirtualDisplayResolution(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setCustomVirtualDisplayResolution(context: Context, resolution: CustomVirtualDisplayResolution) =
        setCustomVirtualDisplayResolution(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), resolution)

    fun loadDefaultDirectTouch(context: Context): Boolean {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return prefs.getBoolean(KEY_DEFAULT_DIRECT_TOUCH, false)
    }

    fun saveDefaultDirectTouch(context: Context, enabled: Boolean) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putBoolean(KEY_DEFAULT_DIRECT_TOUCH, enabled)
            .apply()
    }

    internal fun loadAutoShowKeyboard(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_AUTO_SHOW_KEYBOARD, true)

    internal fun saveAutoShowKeyboard(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_AUTO_SHOW_KEYBOARD, enabled).apply()
    }

    fun loadAutoShowKeyboard(context: Context): Boolean =
        loadAutoShowKeyboard(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun saveAutoShowKeyboard(context: Context, enabled: Boolean) =
        saveAutoShowKeyboard(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    /**
     * Form-factor-aware default trackpad gesture preset for fresh installs:
     * - Tablets & large foldables (`smallestWidthDp >= 600`) default to [GesturePreset.CHORDED_MODIFIER]
     * - Phones (`smallestWidthDp < 600`) default to [GesturePreset.ONE_HANDED_CAPSULE]
     * Both defaults stay 100% conflict-free with Chinese ROM 3-finger screenshot/split-screen gestures.
     */
    internal fun defaultGesturePresetForSmallestWidthDp(smallestWidthDp: Int): GesturePreset =
        if (smallestWidthDp >= 600) {
            GesturePreset.CHORDED_MODIFIER
        } else {
            GesturePreset.ONE_HANDED_CAPSULE
        }

    /**
     * Detects whether this APK was updated in-place over an earlier install using Android's
     * package timestamps (`lastUpdateTime > firstInstallTime`). Returns `null` when unavailable.
     */
    private fun isAppUpgradeInstall(context: Context): Boolean? = try {
        val pm = context.packageManager
        val info = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            pm.getPackageInfo(context.packageName, PackageManager.PackageInfoFlags.of(0L))
        } else {
            @Suppress("DEPRECATION")
            pm.getPackageInfo(context.packageName, 0)
        }
        info.lastUpdateTime > info.firstInstallTime
    } catch (_: Throwable) {
        null
    }

    /**
     * Resolves the effective gesture preset from [prefs]:
     * 1. Explicit persisted [KEY_TOUCHPAD_PRESET] always wins.
     * 2. On real in-place upgrades (`isAppUpgrade == true` with no [KEY_TOUCHPAD_PRESET]),
     *    preserves [GesturePreset.MAC_NATIVE] and persists it once so existing users never
     *    silently lose 3-finger trackpad gestures.
     * 3. On fresh installs (`isAppUpgrade == false`), selects the form-factor-safe default
     *    regardless of any Home-launch bootstrap keys (`KEY_LAST_UPDATE_CHECK_MS`,
     *    `KEY_HAS_PROMPTED_NOTIFICATIONS`, etc.) and persists it once so future updates keep it.
     * 4. When [isAppUpgrade] is `null` (unit tests / headless calls without `PackageInfo`),
     *    ignores [BOOTSTRAP_ONLY_PREF_KEYS] so update-check & notification-prompt writes never
     *    falsely trigger upgrade mode.
     */
    internal fun resolveInitialGesturePreset(
        prefs: SharedPreferences,
        smallestWidthDp: Int? = null,
        isAppUpgrade: Boolean? = null
    ): GesturePreset {
        val persisted = prefs.getString(KEY_TOUCHPAD_PRESET, null)
        if (!persisted.isNullOrBlank()) {
            return GesturePreset.fromPrefKey(persisted)
        }
        val resolved = when (isAppUpgrade) {
            true -> GesturePreset.MAC_NATIVE
            false -> if (smallestWidthDp != null && smallestWidthDp > 0) {
                defaultGesturePresetForSmallestWidthDp(smallestWidthDp)
            } else {
                TouchpadTuningConfig.DEFAULT.preset
            }
            null -> {
                val hasNonBootstrapUserPrefs = prefs.all.keys.any { it !in BOOTSTRAP_ONLY_PREF_KEYS }
                when {
                    hasNonBootstrapUserPrefs -> GesturePreset.MAC_NATIVE
                    smallestWidthDp != null && smallestWidthDp > 0 ->
                        defaultGesturePresetForSmallestWidthDp(smallestWidthDp)
                    else -> TouchpadTuningConfig.DEFAULT.preset
                }
            }
        }
        if (isAppUpgrade != null) {
            prefs.edit().putString(KEY_TOUCHPAD_PRESET, resolved.prefKey).apply()
        }
        return resolved
    }

    internal fun loadTouchpadTuningConfig(
        prefs: SharedPreferences,
        smallestWidthDp: Int? = null,
        isAppUpgrade: Boolean? = null
    ): TouchpadTuningConfig {
        val defaults = TouchpadTuningConfig.DEFAULT
        return TouchpadTuningConfig(
            preset = resolveInitialGesturePreset(prefs, smallestWidthDp, isAppUpgrade),
            pointerSpeed = prefs.getFloat(KEY_TOUCHPAD_POINTER_SPEED, defaults.pointerSpeed),
            scrollSpeed = prefs.getFloat(KEY_TOUCHPAD_SCROLL_SPEED, defaults.scrollSpeed),
            naturalScroll = prefs.getBoolean(KEY_TOUCHPAD_NATURAL_SCROLL, defaults.naturalScroll),
            scrollInertiaEnabled = prefs.getBoolean(KEY_TOUCHPAD_SCROLL_INERTIA, defaults.scrollInertiaEnabled),
            dragLockEnabled = prefs.getBoolean(KEY_TOUCHPAD_DRAG_LOCK, defaults.dragLockEnabled),
            twoFingerBackForwardEnabled = prefs.getBoolean(
                KEY_TOUCHPAD_TWO_FINGER_BACK_FORWARD,
                defaults.twoFingerBackForwardEnabled
            ),
            threeFingerRole = ThreeFingerRole.fromPrefKey(
                prefs.getString(KEY_TOUCHPAD_THREE_FINGER_ROLE, defaults.threeFingerRole.prefKey)
            ),
            chordedSecondaryRole = ChordedSecondaryRole.fromPrefKey(
                prefs.getString(KEY_TOUCHPAD_CHORDED_SECONDARY_ROLE, defaults.chordedSecondaryRole.prefKey)
            )
        ).sanitized()
    }

    internal fun saveTouchpadTuningConfig(prefs: SharedPreferences, config: TouchpadTuningConfig) {
        val clean = config.sanitized()
        prefs.edit()
            .putString(KEY_TOUCHPAD_PRESET, clean.preset.prefKey)
            .putFloat(KEY_TOUCHPAD_POINTER_SPEED, clean.pointerSpeed)
            .putFloat(KEY_TOUCHPAD_SCROLL_SPEED, clean.scrollSpeed)
            .putBoolean(KEY_TOUCHPAD_NATURAL_SCROLL, clean.naturalScroll)
            .putBoolean(KEY_TOUCHPAD_SCROLL_INERTIA, clean.scrollInertiaEnabled)
            .putBoolean(KEY_TOUCHPAD_DRAG_LOCK, clean.dragLockEnabled)
            .putBoolean(KEY_TOUCHPAD_TWO_FINGER_BACK_FORWARD, clean.twoFingerBackForwardEnabled)
            .putString(KEY_TOUCHPAD_THREE_FINGER_ROLE, clean.threeFingerRole.prefKey)
            .putString(KEY_TOUCHPAD_CHORDED_SECONDARY_ROLE, clean.chordedSecondaryRole.prefKey)
            .apply()
    }

    fun loadTouchpadTuningConfig(context: Context): TouchpadTuningConfig {
        val swDp = context.resources?.configuration?.smallestScreenWidthDp?.takeIf { it > 0 }
        return loadTouchpadTuningConfig(
            prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE),
            smallestWidthDp = swDp,
            isAppUpgrade = isAppUpgradeInstall(context)
        )
    }

    fun saveTouchpadTuningConfig(context: Context, config: TouchpadTuningConfig) =
        saveTouchpadTuningConfig(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), config)

    internal fun hasPromptedNotifications(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_HAS_PROMPTED_NOTIFICATIONS, false)

    internal fun setHasPromptedNotifications(prefs: SharedPreferences, prompted: Boolean) {
        prefs.edit().putBoolean(KEY_HAS_PROMPTED_NOTIFICATIONS, prompted).apply()
    }

    fun hasPromptedNotifications(context: Context): Boolean =
        hasPromptedNotifications(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setHasPromptedNotifications(context: Context, prompted: Boolean) =
        setHasPromptedNotifications(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), prompted)

    internal fun isRemoteAudioEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_REMOTE_AUDIO_ENABLED, DEFAULT_REMOTE_AUDIO_ENABLED)

    internal fun setRemoteAudioEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_REMOTE_AUDIO_ENABLED, enabled).apply()
    }

    fun isRemoteAudioEnabled(context: Context): Boolean =
        isRemoteAudioEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setRemoteAudioEnabled(context: Context, enabled: Boolean) =
        setRemoteAudioEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun isClipboardSyncEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_CLIPBOARD_SYNC_ENABLED, DEFAULT_CLIPBOARD_SYNC_ENABLED)

    internal fun setClipboardSyncEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_CLIPBOARD_SYNC_ENABLED, enabled).apply()
    }

    fun isClipboardSyncEnabled(context: Context): Boolean =
        isClipboardSyncEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setClipboardSyncEnabled(context: Context, enabled: Boolean) =
        setClipboardSyncEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun isP2pEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_P2P_ENABLED, DEFAULT_P2P_ENABLED)

    internal fun setP2pEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_P2P_ENABLED, enabled).apply()
    }

    fun isP2pEnabled(context: Context): Boolean =
        isP2pEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setP2pEnabled(context: Context, enabled: Boolean) =
        setP2pEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun getCustomRelayUrl(prefs: SharedPreferences): String =
        prefs.getString(KEY_CUSTOM_RELAY_URL, DEFAULT_CUSTOM_RELAY_URL)?.trim().orEmpty()

    internal fun setCustomRelayUrl(prefs: SharedPreferences, url: String) {
        prefs.edit().putString(KEY_CUSTOM_RELAY_URL, url.trim()).apply()
    }

    fun getCustomRelayUrl(context: Context): String =
        getCustomRelayUrl(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setCustomRelayUrl(context: Context, url: String) =
        setCustomRelayUrl(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), url)

    internal fun getUsbTransportMode(prefs: SharedPreferences): UsbTransportMode =
        UsbTransportMode.fromPrefKey(
            prefs.getString(KEY_USB_TRANSPORT_MODE, DEFAULT_USB_TRANSPORT_MODE.prefKey)
        )

    internal fun setUsbTransportMode(prefs: SharedPreferences, mode: UsbTransportMode) {
        prefs.edit().putString(KEY_USB_TRANSPORT_MODE, mode.prefKey).apply()
    }

    fun getUsbTransportMode(context: Context): UsbTransportMode =
        getUsbTransportMode(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setUsbTransportMode(context: Context, mode: UsbTransportMode) =
        setUsbTransportMode(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), mode)

    fun loadUpdateChannelKey(context: Context): String {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return prefs.getString(KEY_UPDATE_CHANNEL, "stable") ?: "stable"
    }

    fun saveUpdateChannelKey(context: Context, channelKey: String) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_UPDATE_CHANNEL, channelKey)
            .apply()
    }

    fun loadLastUpdateCheckMs(context: Context): Long {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return prefs.getLong(KEY_LAST_UPDATE_CHECK_MS, 0L)
    }

    fun saveLastUpdateCheckMs(context: Context, timestampMs: Long) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putLong(KEY_LAST_UPDATE_CHECK_MS, timestampMs)
            .apply()
    }

    fun shouldRunBackgroundUpdateCheck(context: Context, nowMs: Long = System.currentTimeMillis()): Boolean {
        val last = loadLastUpdateCheckMs(context)
        return last <= 0L || (nowMs - last) >= UPDATE_CHECK_INTERVAL_MS
    }

    internal fun normalizePreferredRefreshHz(hz: Int): Int = when (hz) {
        60, 120 -> hz
        else -> DEFAULT_PREFERRED_REFRESH_HZ
    }

    fun resolveTargetRefreshHz(preferredRefreshHz: Int, maxPanelHz: Int): Int {
        val panelCap = if (maxPanelHz >= 120) 120 else 60
        return when (normalizePreferredRefreshHz(preferredRefreshHz)) {
            60 -> 60
            120 -> panelCap
            else -> panelCap
        }
    }

    internal fun getPreferredRefreshHz(prefs: SharedPreferences): Int =
        normalizePreferredRefreshHz(prefs.getInt(KEY_PREFERRED_REFRESH_HZ, DEFAULT_PREFERRED_REFRESH_HZ))

    internal fun setPreferredRefreshHz(prefs: SharedPreferences, hz: Int) {
        prefs.edit().putInt(KEY_PREFERRED_REFRESH_HZ, normalizePreferredRefreshHz(hz)).apply()
    }

    fun getPreferredRefreshHz(context: Context): Int =
        getPreferredRefreshHz(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setPreferredRefreshHz(context: Context, hz: Int) =
        setPreferredRefreshHz(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), hz)

    internal fun normalizeDisplayPlacement(placement: String?, defaultPlacement: String): String =
        when (placement?.trim()?.lowercase()) {
            "right", "left", "corner" -> placement.trim().lowercase()
            else -> defaultPlacement
        }

    internal fun getTabletDisplayPlacement(prefs: SharedPreferences, isTablet: Boolean = true): String {
        val fallback = if (isTablet) DEFAULT_TABLET_DISPLAY_PLACEMENT else DEFAULT_PHONE_DISPLAY_PLACEMENT
        return normalizeDisplayPlacement(prefs.getString(KEY_TABLET_DISPLAY_PLACEMENT, null), fallback)
    }

    internal fun setTabletDisplayPlacement(prefs: SharedPreferences, placement: String) {
        val normalized = normalizeDisplayPlacement(placement, DEFAULT_TABLET_DISPLAY_PLACEMENT)
        prefs.edit().putString(KEY_TABLET_DISPLAY_PLACEMENT, normalized).apply()
    }

    fun getTabletDisplayPlacement(context: Context, isTablet: Boolean = true): String =
        getTabletDisplayPlacement(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), isTablet)

    fun getDisplayPlacement(context: Context, formFactor: DeviceFormFactor): String =
        getTabletDisplayPlacement(context, isTablet = formFactor == DeviceFormFactor.TABLET)

    fun setTabletDisplayPlacement(context: Context, placement: String) =
        setTabletDisplayPlacement(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), placement)

    internal fun isClientCursorEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_CLIENT_CURSOR_ENABLED, DEFAULT_CLIENT_CURSOR_ENABLED)

    internal fun setClientCursorEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_CLIENT_CURSOR_ENABLED, enabled).apply()
    }

    fun isClientCursorEnabled(context: Context): Boolean =
        isClientCursorEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setClientCursorEnabled(context: Context, enabled: Boolean) =
        setClientCursorEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun normalizeVideoColorMode(mode: String?): String =
        when (mode?.trim()?.lowercase()) {
            "auto", "8bit_420", "10bit_420", "444" -> mode.trim().lowercase()
            else -> DEFAULT_VIDEO_COLOR_MODE
        }

    internal fun getVideoColorMode(prefs: SharedPreferences): String =
        normalizeVideoColorMode(prefs.getString(KEY_VIDEO_COLOR_MODE, DEFAULT_VIDEO_COLOR_MODE))

    internal fun setVideoColorMode(prefs: SharedPreferences, mode: String) {
        prefs.edit().putString(KEY_VIDEO_COLOR_MODE, normalizeVideoColorMode(mode)).apply()
    }

    fun getVideoColorMode(context: Context): String =
        getVideoColorMode(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setVideoColorMode(context: Context, mode: String) =
        setVideoColorMode(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), mode)

    internal fun isSwapCtrlCmdEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_SWAP_CTRL_CMD, DEFAULT_SWAP_CTRL_CMD)

    internal fun setSwapCtrlCmdEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_SWAP_CTRL_CMD, enabled).apply()
    }

    fun isSwapCtrlCmdEnabled(context: Context): Boolean =
        isSwapCtrlCmdEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setSwapCtrlCmdEnabled(context: Context, enabled: Boolean) =
        setSwapCtrlCmdEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun isAutoAcceptFilesEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_AUTO_ACCEPT_FILES, DEFAULT_AUTO_ACCEPT_FILES)

    internal fun setAutoAcceptFilesEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_AUTO_ACCEPT_FILES, enabled).apply()
    }

    fun isAutoAcceptFilesEnabled(context: Context): Boolean =
        isAutoAcceptFilesEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setAutoAcceptFilesEnabled(context: Context, enabled: Boolean) =
        setAutoAcceptFilesEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun isTelemetryHudEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_TELEMETRY_HUD_ENABLED, DEFAULT_TELEMETRY_HUD_ENABLED)

    internal fun setTelemetryHudEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_TELEMETRY_HUD_ENABLED, enabled).apply()
    }

    fun isTelemetryHudEnabled(context: Context): Boolean =
        isTelemetryHudEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setTelemetryHudEnabled(context: Context, enabled: Boolean) =
        setTelemetryHudEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun getDockHandleAnchorRaw(prefs: SharedPreferences, isPortrait: Boolean): Pair<String, Float> {
        val edgeKey = if (isPortrait) KEY_DOCK_HANDLE_PORTRAIT_EDGE else KEY_DOCK_HANDLE_LANDSCAPE_EDGE
        val ratioKey = if (isPortrait) KEY_DOCK_HANDLE_PORTRAIT_RATIO else KEY_DOCK_HANDLE_LANDSCAPE_RATIO
        val edge = prefs.getString(edgeKey, "bottom")?.trim()?.lowercase().orEmpty().ifEmpty { "bottom" }
        val ratio = prefs.getFloat(ratioKey, 0.5f)
        return edge to ratio
    }

    internal fun setDockHandleAnchorRaw(
        prefs: SharedPreferences,
        isPortrait: Boolean,
        edgeKeyName: String,
        ratio: Float
    ) {
        val edgeKey = if (isPortrait) KEY_DOCK_HANDLE_PORTRAIT_EDGE else KEY_DOCK_HANDLE_LANDSCAPE_EDGE
        val ratioKey = if (isPortrait) KEY_DOCK_HANDLE_PORTRAIT_RATIO else KEY_DOCK_HANDLE_LANDSCAPE_RATIO
        prefs.edit()
            .putString(edgeKey, edgeKeyName.trim().lowercase().ifEmpty { "bottom" })
            .putFloat(ratioKey, if (ratio.isFinite()) ratio else 0.5f)
            .apply()
    }

    fun getDockHandleAnchorRaw(context: Context, isPortrait: Boolean): Pair<String, Float> =
        getDockHandleAnchorRaw(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), isPortrait)

    fun setDockHandleAnchorRaw(context: Context, isPortrait: Boolean, edgeKeyName: String, ratio: Float) =
        setDockHandleAnchorRaw(
            context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE),
            isPortrait,
            edgeKeyName,
            ratio
        )

    fun sanitizeGamepadStickDeadzone(value: Float): Float =
        HardwareGamepadConfig.sanitizeStickDeadzone(value)

    fun sanitizeGamepadRumbleIntensity(value: Float): Float =
        if (value.isFinite()) value.coerceIn(0f, 1f) else DEFAULT_GAMEPAD_RUMBLE_INTENSITY

    internal fun getGamepadEmulationMode(prefs: SharedPreferences): GamepadEmulationMode =
        GamepadEmulationMode.fromPrefKey(
            prefs.getString(KEY_GAMEPAD_EMULATION_MODE, DEFAULT_GAMEPAD_EMULATION_MODE.prefKey)
        )

    internal fun setGamepadEmulationMode(prefs: SharedPreferences, mode: GamepadEmulationMode) {
        prefs.edit().putString(KEY_GAMEPAD_EMULATION_MODE, mode.prefKey).apply()
    }

    fun getGamepadEmulationMode(context: Context): GamepadEmulationMode =
        getGamepadEmulationMode(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setGamepadEmulationMode(context: Context, mode: GamepadEmulationMode) =
        setGamepadEmulationMode(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), mode)

    internal fun getGamepadStickDeadzone(prefs: SharedPreferences): Float =
        sanitizeGamepadStickDeadzone(
            prefs.getFloat(KEY_GAMEPAD_STICK_DEADZONE, DEFAULT_GAMEPAD_STICK_DEADZONE)
        )

    internal fun setGamepadStickDeadzone(prefs: SharedPreferences, deadzone: Float) {
        prefs.edit().putFloat(KEY_GAMEPAD_STICK_DEADZONE, sanitizeGamepadStickDeadzone(deadzone)).apply()
    }

    fun getGamepadStickDeadzone(context: Context): Float =
        getGamepadStickDeadzone(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setGamepadStickDeadzone(context: Context, deadzone: Float) =
        setGamepadStickDeadzone(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), deadzone)

    internal fun isGamepadSwapNintendoButtonsEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_GAMEPAD_SWAP_NINTENDO_BUTTONS, DEFAULT_GAMEPAD_SWAP_NINTENDO_BUTTONS)

    internal fun setGamepadSwapNintendoButtonsEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_GAMEPAD_SWAP_NINTENDO_BUTTONS, enabled).apply()
    }

    fun isGamepadSwapNintendoButtonsEnabled(context: Context): Boolean =
        isGamepadSwapNintendoButtonsEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setGamepadSwapNintendoButtonsEnabled(context: Context, enabled: Boolean) =
        setGamepadSwapNintendoButtonsEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun isGamepadRumbleEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_GAMEPAD_RUMBLE_ENABLED, DEFAULT_GAMEPAD_RUMBLE_ENABLED)

    internal fun setGamepadRumbleEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_GAMEPAD_RUMBLE_ENABLED, enabled).apply()
    }

    fun isGamepadRumbleEnabled(context: Context): Boolean =
        isGamepadRumbleEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setGamepadRumbleEnabled(context: Context, enabled: Boolean) =
        setGamepadRumbleEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun getGamepadRumbleIntensity(prefs: SharedPreferences): Float =
        sanitizeGamepadRumbleIntensity(
            prefs.getFloat(KEY_GAMEPAD_RUMBLE_INTENSITY, DEFAULT_GAMEPAD_RUMBLE_INTENSITY)
        )

    internal fun setGamepadRumbleIntensity(prefs: SharedPreferences, intensity: Float) {
        prefs.edit().putFloat(KEY_GAMEPAD_RUMBLE_INTENSITY, sanitizeGamepadRumbleIntensity(intensity)).apply()
    }

    fun getGamepadRumbleIntensity(context: Context): Float =
        getGamepadRumbleIntensity(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setGamepadRumbleIntensity(context: Context, intensity: Float) =
        setGamepadRumbleIntensity(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), intensity)

    internal fun isGamepadPhoneRumbleFallbackEnabled(prefs: SharedPreferences): Boolean =
        prefs.getBoolean(KEY_GAMEPAD_PHONE_RUMBLE_FALLBACK, DEFAULT_GAMEPAD_PHONE_RUMBLE_FALLBACK)

    internal fun setGamepadPhoneRumbleFallbackEnabled(prefs: SharedPreferences, enabled: Boolean) {
        prefs.edit().putBoolean(KEY_GAMEPAD_PHONE_RUMBLE_FALLBACK, enabled).apply()
    }

    fun isGamepadPhoneRumbleFallbackEnabled(context: Context): Boolean =
        isGamepadPhoneRumbleFallbackEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun setGamepadPhoneRumbleFallbackEnabled(context: Context, enabled: Boolean) =
        setGamepadPhoneRumbleFallbackEnabled(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), enabled)

    internal fun loadVirtualGamepadConfig(prefs: SharedPreferences): VirtualGamepadConfig =
        VirtualGamepadConfig.fromJson(prefs.getString(KEY_VIRTUAL_GAMEPAD_CONFIG, null))

    internal fun saveVirtualGamepadConfig(prefs: SharedPreferences, config: VirtualGamepadConfig) {
        prefs.edit().putString(KEY_VIRTUAL_GAMEPAD_CONFIG, config.sanitized().toJsonString()).apply()
    }

    fun loadVirtualGamepadConfig(context: Context): VirtualGamepadConfig =
        loadVirtualGamepadConfig(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    fun saveVirtualGamepadConfig(context: Context, config: VirtualGamepadConfig) =
        saveVirtualGamepadConfig(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), config)

    internal fun loadHomeSnapshot(
        prefs: SharedPreferences,
        smallestWidthDp: Int? = null,
        isAppUpgrade: Boolean? = null
    ): HomePreferencesSnapshot =
        HomePreferencesSnapshot(
            zoomPreset = DisplayZoomPreset.fromKey(
                prefs.getString(KEY_DISPLAY_ZOOM_PRESET, DisplayZoomPreset.STANDARD.key)
            ),
            defaultDirectTouch = prefs.getBoolean(KEY_DEFAULT_DIRECT_TOUCH, false),
            autoShowKeyboard = prefs.getBoolean(KEY_AUTO_SHOW_KEYBOARD, true),
            remoteAudioEnabled = isRemoteAudioEnabled(prefs),
            clipboardSyncEnabled = isClipboardSyncEnabled(prefs),
            swapCtrlCmdEnabled = isSwapCtrlCmdEnabled(prefs),
            autoAcceptFilesEnabled = isAutoAcceptFilesEnabled(prefs),
            p2pEnabled = isP2pEnabled(prefs),
            customRelayUrl = getCustomRelayUrl(prefs),
            usbTransportMode = getUsbTransportMode(prefs),
            updateChannelKey = prefs.getString(KEY_UPDATE_CHANNEL, "stable") ?: "stable",
            preferredRefreshHz = getPreferredRefreshHz(prefs),
            videoColorMode = getVideoColorMode(prefs),
            clientCursorEnabled = isClientCursorEnabled(prefs),
            telemetryHudEnabled = isTelemetryHudEnabled(prefs),
            touchpadConfig = loadTouchpadTuningConfig(prefs, smallestWidthDp, isAppUpgrade)
        )

    fun loadHomeSnapshot(context: Context): HomePreferencesSnapshot {
        val swDp = context.resources?.configuration?.smallestScreenWidthDp?.takeIf { it > 0 }
        return loadHomeSnapshot(
            prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE),
            smallestWidthDp = swDp,
            isAppUpgrade = isAppUpgradeInstall(context)
        )
    }
}
