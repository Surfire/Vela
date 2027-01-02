package app.vela.android.ui

import android.app.UiModeManager
import android.content.Context
import android.content.pm.PackageManager
import android.content.res.Configuration

/**
 * Hardware & UI form-factor capabilities used to adapt Vela cleanly across
 * phones, tablets, foldables, and 10-foot Android TV / set-top boxes.
 */
data class DeviceHardwareProfile(
    val isTv: Boolean,
    val hasTouchscreen: Boolean,
    val hasLeanback: Boolean,
    val hasCamera: Boolean
) {
    /** Whether QR camera scanning can be offered as a real pairing path on this device. */
    val supportsCameraQrPairing: Boolean
        get() = hasCamera && !isTv
}

/**
 * Pure JVM-testable device form-factor & capability policy.
 */
object DeviceFormFactorPolicy {
    fun resolve(
        uiModeType: Int,
        hasTouchscreen: Boolean,
        hasLeanback: Boolean,
        hasCamera: Boolean
    ): DeviceHardwareProfile {
        val normalizedUiMode = uiModeType and Configuration.UI_MODE_TYPE_MASK
        val isTv = normalizedUiMode == Configuration.UI_MODE_TYPE_TELEVISION ||
            (hasLeanback && !hasTouchscreen)
        return DeviceHardwareProfile(
            isTv = isTv,
            hasTouchscreen = hasTouchscreen,
            hasLeanback = hasLeanback,
            hasCamera = hasCamera
        )
    }
}

/**
 * Canonical Android runtime detector for TV mode, touchscreen, Leanback, and camera support.
 */
object VelaDeviceFormFactor {
    fun resolve(context: Context): DeviceHardwareProfile {
        val uiModeManager = context.getSystemService(Context.UI_MODE_SERVICE) as? UiModeManager
        val configUiMode = context.resources.configuration.uiMode and Configuration.UI_MODE_TYPE_MASK
        val effectiveUiMode = if (
            uiModeManager?.currentModeType == Configuration.UI_MODE_TYPE_TELEVISION ||
            configUiMode == Configuration.UI_MODE_TYPE_TELEVISION
        ) {
            Configuration.UI_MODE_TYPE_TELEVISION
        } else {
            configUiMode
        }
        val pm = context.packageManager
        val hasTouchscreen = pm.hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN)
        val hasLeanback = pm.hasSystemFeature(PackageManager.FEATURE_LEANBACK)
        val hasCamera = pm.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
        return DeviceFormFactorPolicy.resolve(
            uiModeType = effectiveUiMode,
            hasTouchscreen = hasTouchscreen,
            hasLeanback = hasLeanback,
            hasCamera = hasCamera
        )
    }

    fun isTelevision(context: Context): Boolean = resolve(context).isTv

    fun hasCamera(context: Context): Boolean = resolve(context).hasCamera

    fun hasTouchscreen(context: Context): Boolean = resolve(context).hasTouchscreen
}
