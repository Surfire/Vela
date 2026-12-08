package app.vela.android.prefs

import android.content.Context
import android.content.SharedPreferences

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
    private const val KEY_UPDATE_CHANNEL = "update_channel"
    private const val KEY_LAST_UPDATE_CHECK_MS = "last_update_check_ms"
    const val DEFAULT_REMOTE_AUDIO_ENABLED: Boolean = true
    const val DEFAULT_CLIPBOARD_SYNC_ENABLED: Boolean = true
    const val DEFAULT_P2P_ENABLED: Boolean = true
    const val DEFAULT_CUSTOM_RELAY_URL: String = ""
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

    fun loadAutoShowKeyboard(context: Context): Boolean {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return prefs.getBoolean(KEY_AUTO_SHOW_KEYBOARD, true)
    }

    fun saveAutoShowKeyboard(context: Context, enabled: Boolean) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putBoolean(KEY_AUTO_SHOW_KEYBOARD, enabled)
            .apply()
    }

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
}
