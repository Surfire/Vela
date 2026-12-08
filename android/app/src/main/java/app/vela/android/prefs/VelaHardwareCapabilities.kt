package app.vela.android.prefs

import android.content.Context
import android.content.pm.PackageManager
import android.hardware.display.DisplayManager
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.view.Display
import android.view.InputDevice
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * Runtime hardware capability probe for adaptive 120Hz refresh rate,
 * hardware HEVC 10-bit / 4:4:4 decoder support, and native stylus digitizer detection.
 */
data class VelaHardwareCapabilities(
    val maxRefreshHz: Int,
    val supportsHevc10Bit: Boolean,
    val supportsHevc444: Boolean,
    val supportsStylus: Boolean
) {
    companion object {
        // Android / vendor HEVC Main 4:4:4 profile constant (API 33+ / MediaCodecInfo.CodecProfileLevel)
        const val HEVC_PROFILE_MAIN_444 = 0x10000
        const val HEVC_PROFILE_MAIN_444_10 = 0x20000

        fun probe(context: Context): VelaHardwareCapabilities {
            val display = resolveDisplay(context)
            val maxRefreshHz = probeMaxRefreshHz(display)
            val (supports10Bit, supports444) = probeHevcDecoderCapabilities()
            val supportsStylus = probeStylusSupport(context)
            return VelaHardwareCapabilities(
                maxRefreshHz = maxRefreshHz,
                supportsHevc10Bit = supports10Bit,
                supportsHevc444 = supports444,
                supportsStylus = supportsStylus
            )
        }

        fun resolveDisplay(context: Context): Display? {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                try {
                    context.display?.let { return it }
                } catch (_: Throwable) {
                }
            }
            return try {
                val dm = context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
                dm?.getDisplay(Display.DEFAULT_DISPLAY)
            } catch (_: Throwable) {
                null
            }
        }

        /**
         * Finds the best Display.Mode ID matching the active physical resolution and desired
         * refresh rate (`targetHz`, e.g. 120 or 60). Returns 0 if no specific override is needed.
         */
        fun findPreferredDisplayModeId(display: Display?, targetHz: Int): Int {
            if (display == null) return 0
            val modes = try {
                display.supportedModes
            } catch (_: Throwable) {
                return 0
            }
            if (modes.isEmpty()) return 0

            val activeMode = try {
                display.mode
            } catch (_: Throwable) {
                modes.first()
            }
            val sameResModes = modes.filter {
                it.physicalWidth == activeMode.physicalWidth &&
                    it.physicalHeight == activeMode.physicalHeight
            }.ifEmpty { modes.toList() }

            val chosen = if (targetHz >= 120) {
                sameResModes.maxByOrNull { it.refreshRate }
            } else {
                sameResModes.minByOrNull { abs(it.refreshRate - targetHz.toFloat()) }
            }
            return chosen?.modeId ?: 0
        }

        private fun probeMaxRefreshHz(display: Display?): Int {
            if (display == null) return 60
            return try {
                val modes = display.supportedModes
                if (modes.isEmpty()) {
                    pickMaxRefreshHz(listOf(display.refreshRate))
                } else {
                    val active = display.mode
                    val matchingRes = modes.filter {
                        it.physicalWidth == active.physicalWidth &&
                            it.physicalHeight == active.physicalHeight
                    }
                    val source = if (matchingRes.isNotEmpty()) matchingRes else modes.toList()
                    pickMaxRefreshHz(source.map { it.refreshRate })
                }
            } catch (_: Throwable) {
                60
            }
        }

        internal fun pickMaxRefreshHz(refreshRates: List<Float>): Int {
            val highest = refreshRates
                .filter { it.isFinite() && it > 0f }
                .maxOrNull() ?: 60f
            return when {
                highest >= 115f -> 120
                highest >= 85f -> 90
                else -> highest.roundToInt().coerceIn(60, 120)
            }
        }

        private fun probeHevcDecoderCapabilities(): Pair<Boolean, Boolean> {
            var supports10Bit = false
            var supports444 = false
            try {
                val codecs = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
                for (info in codecs) {
                    if (info.isEncoder) continue
                    val isHardware = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        info.isHardwareAccelerated && !info.isSoftwareOnly
                    } else {
                        !info.name.startsWith("OMX.google.", ignoreCase = true) &&
                            !info.name.startsWith("c2.android.", ignoreCase = true)
                    }
                    if (!isHardware) continue
                    val hasHevc = info.supportedTypes.any {
                        it.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true)
                    }
                    if (!hasHevc) continue
                    val caps = try {
                        info.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_HEVC)
                    } catch (_: Throwable) {
                        continue
                    }
                    val profiles = caps.profileLevels.map { it.profile }.toIntArray()
                    val (tenBit, chroma444) = detectHevcProfileSupport(
                        profiles = profiles,
                        sdkInt = Build.VERSION.SDK_INT
                    )
                    if (tenBit) supports10Bit = true
                    if (chroma444) supports444 = true
                }
            } catch (_: Throwable) {
            }
            return supports10Bit to supports444
        }

        internal fun detectHevcProfileSupport(
            profiles: IntArray,
            sdkInt: Int = Build.VERSION.SDK_INT
        ): Pair<Boolean, Boolean> {
            var has10Bit = false
            var has444 = false
            for (profile in profiles) {
                if (profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10 ||
                    profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10 ||
                    profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10Plus
                ) {
                    has10Bit = true
                }
                if (profile == HEVC_PROFILE_MAIN_444 ||
                    (sdkInt >= Build.VERSION_CODES.TIRAMISU && profile == HEVC_PROFILE_MAIN_444_10)
                ) {
                    has444 = true
                }
            }
            return has10Bit to has444
        }

        private fun probeStylusSupport(context: Context): Boolean {
            try {
                val pm = context.packageManager
                if (pm.hasSystemFeature("android.hardware.touchscreen.stylus") ||
                    pm.hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN)
                ) {
                    return true
                }
            } catch (_: Throwable) {
            }
            return try {
                InputDevice.getDeviceIds().any { id ->
                    val dev = InputDevice.getDevice(id)
                    dev != null && dev.supportsSource(InputDevice.SOURCE_STYLUS)
                }
            } catch (_: Throwable) {
                true
            }
        }
    }
}
