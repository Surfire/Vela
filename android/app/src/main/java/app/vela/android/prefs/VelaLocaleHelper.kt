package app.vela.android.prefs

import android.app.Activity
import android.app.LocaleManager
import android.content.Context
import android.content.res.Configuration
import android.os.Build
import android.os.LocaleList
import java.util.Locale

/**
 * Platform-native per-app locale helper with zero third-party dependencies.
 *
 * - On Android 13+ (API 33+), synchronizes with system [LocaleManager.setApplicationLocales]
 *   so Per-App Language settings in Android System Settings stay in sync with Vela's in-app picker.
 * - On Android 10–12 (API 29–32), wraps the Activity base context with [Configuration.setLocale]
 *   and [Context.createConfigurationContext].
 */
object VelaLocaleHelper {
    fun toLocale(languageTag: String): Locale? {
        return when (VelaAppPrefs.normalizeAppLanguage(languageTag)) {
            VelaAppPrefs.APP_LANGUAGE_ENGLISH -> Locale.ENGLISH
            VelaAppPrefs.APP_LANGUAGE_CHINESE_SIMPLIFIED -> Locale.SIMPLIFIED_CHINESE
            else -> null
        }
    }

    fun wrapContext(base: Context): Context {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            // Android 13+ applies LocaleManager application locales automatically to resources.
            return base
        }
        val tag = VelaAppPrefs.getAppLanguage(base)
        val targetLocale = toLocale(tag) ?: return base
        Locale.setDefault(targetLocale)
        val config = Configuration(base.resources.configuration)
        config.setLocale(targetLocale)
        config.setLocales(LocaleList(targetLocale))
        return base.createConfigurationContext(config)
    }

    fun applyAppLanguage(context: Context, languageTag: String, activityToRecreate: Activity? = null) {
        val normalized = VelaAppPrefs.normalizeAppLanguage(languageTag)
        VelaAppPrefs.setAppLanguage(context, normalized)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val localeManager = context.getSystemService(LocaleManager::class.java)
            val localeList = when (normalized) {
                VelaAppPrefs.APP_LANGUAGE_ENGLISH -> LocaleList.forLanguageTags("en")
                VelaAppPrefs.APP_LANGUAGE_CHINESE_SIMPLIFIED -> LocaleList.forLanguageTags("zh-Hans")
                else -> LocaleList.getEmptyLocaleList()
            }
            localeManager?.applicationLocales = localeList
        } else {
            activityToRecreate?.recreate()
        }
    }
}
