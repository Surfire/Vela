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
}
