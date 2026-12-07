package app.vela.android.prefs

import android.content.Context

/**
 * Persistent user preferences stored in `"vela_settings"` SharedPreferences.
 */
object VelaAppPrefs {
    private const val PREFS_NAME = "vela_settings"
    private const val KEY_DISPLAY_ZOOM_PRESET = "display_zoom_preset"
    private const val KEY_DEFAULT_DIRECT_TOUCH = "default_direct_touch"
    private const val KEY_AUTO_SHOW_KEYBOARD = "auto_show_keyboard"
    private const val KEY_UPDATE_CHANNEL = "update_channel"
    private const val KEY_LAST_UPDATE_CHECK_MS = "last_update_check_ms"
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
