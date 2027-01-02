package app.vela.android.video

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.view.PixelCopy
import android.view.Surface
import android.view.SurfaceView
import android.view.View
import android.widget.ImageView
import app.vela.android.diagnostics.VelaDiagnosticLog
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.roundToInt

/**
 * Resolved Android `MediaFormat` & NDK `nativeSetNdkVideoConfig` color-space constants derived
 * from negotiated `DisplayChanged` protocol strings (`bt709`/`display_p3`/`bt2020`, `srgb`/`bt709`/`pq`/`hlg`).
 */
internal data class VideoColorSpaceSpec(
    val colorRange: Int = COLOR_RANGE_AUTO,
    val colorStandard: Int = COLOR_STANDARD_BT709,
    val colorTransfer: Int = COLOR_TRANSFER_SDR_VIDEO
) {
    val isHdr: Boolean
        get() = colorTransfer == COLOR_TRANSFER_ST2084 || colorTransfer == COLOR_TRANSFER_HLG

    companion object {
        // Exact integer values matching both Android MediaFormat.COLOR_* and core/vela-ffi/src/android_ndk_codec.rs
        const val COLOR_RANGE_AUTO: Int = 0
        const val COLOR_RANGE_FULL: Int = 1
        const val COLOR_RANGE_LIMITED: Int = 2
        const val COLOR_STANDARD_BT709: Int = 1
        const val COLOR_STANDARD_BT2020: Int = 6
        const val COLOR_TRANSFER_LINEAR: Int = 1
        const val COLOR_TRANSFER_SDR_VIDEO: Int = 3
        const val COLOR_TRANSFER_ST2084: Int = 6
        const val COLOR_TRANSFER_HLG: Int = 7

        // Exact integer values matching android.content.pm.ActivityInfo.COLOR_MODE_* (pure JVM-safe)
        const val WINDOW_COLOR_MODE_DEFAULT: Int = 0
        const val WINDOW_COLOR_MODE_WIDE_COLOR_GAMUT: Int = 1
        const val WINDOW_COLOR_MODE_HDR: Int = 2

        fun resolveDesiredWindowColorMode(
            colorSpec: VideoColorSpaceSpec,
            colorPrimaries: String?,
            supportsWideColorGamut: Boolean,
            supportsHdr: Boolean
        ): Int {
            if (colorSpec.isHdr) {
                return if (supportsHdr) WINDOW_COLOR_MODE_HDR else WINDOW_COLOR_MODE_DEFAULT
            }
            val normPrimaries = colorPrimaries?.trim()?.lowercase()
            if (normPrimaries == "display_p3" && supportsWideColorGamut) {
                return WINDOW_COLOR_MODE_WIDE_COLOR_GAMUT
            }
            return WINDOW_COLOR_MODE_DEFAULT
        }

        fun fromProtocol(
            colorPrimaries: String?,
            colorTransfer: String?,
            colorMode: String = "auto"
        ): VideoColorSpaceSpec {
            val normPrimaries = colorPrimaries?.trim()?.lowercase().orEmpty()
            val normTransfer = colorTransfer?.trim()?.lowercase().orEmpty()
            val normMode = colorMode.trim().lowercase()

            val transfer = when (normTransfer) {
                "pq", "st2084", "smpte2084" -> COLOR_TRANSFER_ST2084
                "hlg", "arib_std_b67" -> COLOR_TRANSFER_HLG
                "linear" -> COLOR_TRANSFER_LINEAR
                else -> COLOR_TRANSFER_SDR_VIDEO
            }
            val standard = when (normPrimaries) {
                "bt2020", "rec2020" -> COLOR_STANDARD_BT2020
                else -> if (transfer == COLOR_TRANSFER_ST2084 || transfer == COLOR_TRANSFER_HLG) {
                    COLOR_STANDARD_BT2020
                } else {
                    COLOR_STANDARD_BT709
                }
            }
            val range = when {
                transfer == COLOR_TRANSFER_ST2084 || transfer == COLOR_TRANSFER_HLG -> COLOR_RANGE_LIMITED
                normMode == "444" -> COLOR_RANGE_FULL
                else -> COLOR_RANGE_AUTO
            }
            return VideoColorSpaceSpec(
                colorRange = range,
                colorStandard = standard,
                colorTransfer = transfer
            )
        }
    }
}

/**
 * Pure Kotlin codec reconfiguration key matching `vela-protocol` `VideoFrameHeader` flags:
 * reconfigures hardware MediaCodec whenever dimensions, codec, 10-bit depth, 4:4:4 chroma,
 * or negotiated color space changes.
 */
internal data class VideoCodecConfigKey(
    val width: Int,
    val height: Int,
    val codecId: Int,
    val isTenBit: Boolean,
    val isChroma444: Boolean,
    val colorRange: Int = VideoColorSpaceSpec.COLOR_RANGE_AUTO,
    val colorStandard: Int = VideoColorSpaceSpec.COLOR_STANDARD_BT709,
    val colorTransfer: Int = VideoColorSpaceSpec.COLOR_TRANSFER_SDR_VIDEO
) {
    /**
     * Returns `true` when an already-configured `MediaCodec` can decode [other] in place without
     * teardown & black-screen flash (adaptive playback configured with `KEY_MAX_WIDTH` /
     * `KEY_MAX_HEIGHT` allows seamless DRS resolution changes while `(w,h) <= (maxW,maxH)`).
     */
    fun matchesActiveCodec(
        other: VideoCodecConfigKey,
        adaptiveMaxWidth: Int = 0,
        adaptiveMaxHeight: Int = 0
    ): Boolean {
        if (codecId != other.codecId ||
            isTenBit != other.isTenBit ||
            isChroma444 != other.isChroma444 ||
            colorRange != other.colorRange ||
            colorStandard != other.colorStandard ||
            colorTransfer != other.colorTransfer
        ) {
            return false
        }
        if (adaptiveMaxWidth > 0 && adaptiveMaxHeight > 0) {
            return other.width in 1..adaptiveMaxWidth && other.height in 1..adaptiveMaxHeight
        }
        return width == other.width && height == other.height
    }

    companion object {
        const val VIDEO_FLAG_KEYFRAME: Int = 0x01
        const val VIDEO_FLAG_DISPOSABLE: Int = 0x02
        const val VIDEO_FLAG_TEN_BIT: Int = 0x04
        const val VIDEO_FLAG_CHROMA_444: Int = 0x08

        fun fromFrame(
            width: Int,
            height: Int,
            codecId: Int,
            flags: Int,
            colorSpace: VideoColorSpaceSpec = VideoColorSpaceSpec()
        ): VideoCodecConfigKey =
            VideoCodecConfigKey(
                width = width,
                height = height,
                codecId = codecId,
                isTenBit = (flags and VIDEO_FLAG_TEN_BIT) != 0,
                isChroma444 = (flags and VIDEO_FLAG_CHROMA_444) != 0,
                colorRange = colorSpace.colorRange,
                colorStandard = colorSpace.colorStandard,
                colorTransfer = colorSpace.colorTransfer
            )
    }
}

/**
 * SMPTE ST 2086 mastering display primaries & white point (in `0.00002` / `1/50000` CIE xy units)
 * plus max/min mastering luminance (in `0.0001 cd/m^2` units, matching H.265 SEI `payloadType = 137`).
 */
internal data class St2086MasteringDisplay(
    val redX: Int,
    val redY: Int,
    val greenX: Int,
    val greenY: Int,
    val blueX: Int,
    val blueY: Int,
    val whitePointX: Int,
    val whitePointY: Int,
    val maxLuminance00001Nits: Long,
    val minLuminance00001Nits: Long
) {
    companion object {
        val DEFAULT_DISPLAY_P3_1000 = St2086MasteringDisplay(
            redX = 34_000,         // 0.680 * 50000
            redY = 16_000,         // 0.320 * 50000
            greenX = 13_250,       // 0.265 * 50000
            greenY = 34_500,       // 0.690 * 50000
            blueX = 7_500,         // 0.150 * 50000
            blueY = 3_000,         // 0.060 * 50000
            whitePointX = 15_635,  // 0.3127 * 50000
            whitePointY = 16_450,  // 0.3290 * 50000
            maxLuminance00001Nits = 10_000_000L,
            minLuminance00001Nits = 50L
        )
    }
}

/**
 * Content Light Level Info (`MaxCLL` / `MaxFALL` in `1 cd/m^2` integer units, matching H.265 SEI `144`).
 */
internal data class ContentLightLevelInfo(
    val maxCllNits: Int,
    val maxFallNits: Int
) {
    companion object {
        val DEFAULT_1000_400 = ContentLightLevelInfo(
            maxCllNits = 1_000,
            maxFallNits = 400
        )
    }
}

internal data class ParsedHevcHdrSei(
    val masteringDisplay: St2086MasteringDisplay? = null,
    val contentLightLevel: ContentLightLevelInfo? = null
)

/**
 * Pure JVM-testable HEVC Prefix SEI (`NAL type 39`, payloadType `137` & `144`) parser and
 * CTA-861.3 Static Metadata Descriptor Type 1 25-byte encoder (`MediaFormat.KEY_HDR_STATIC_INFO`),
 * byte-for-byte aligned with `core/vela-ffi/src/android_ndk_codec.rs`.
 */
internal data class Hdr10Cta861StaticMetadata(
    val mastering: St2086MasteringDisplay = St2086MasteringDisplay.DEFAULT_DISPLAY_P3_1000,
    val cll: ContentLightLevelInfo = ContentLightLevelInfo.DEFAULT_1000_400
) {
    fun encodeCta861Type1(): ByteArray {
        val maxLumCdM2 = if (mastering.maxLuminance00001Nits <= 0L) {
            0
        } else {
            ((mastering.maxLuminance00001Nits + 5_000L) / 10_000L).coerceIn(1L, 0xFFFFL).toInt()
        }
        val minLum00001 = mastering.minLuminance00001Nits.coerceIn(0L, 0xFFFFL).toInt()

        val out = ByteArray(CTA861_HDR_STATIC_INFO_LEN)
        out[0] = 0x00 // Static Metadata Descriptor Type 1
        putU16Le(out, 1, mastering.redX)
        putU16Le(out, 3, mastering.redY)
        putU16Le(out, 5, mastering.greenX)
        putU16Le(out, 7, mastering.greenY)
        putU16Le(out, 9, mastering.blueX)
        putU16Le(out, 11, mastering.blueY)
        putU16Le(out, 13, mastering.whitePointX)
        putU16Le(out, 15, mastering.whitePointY)
        putU16Le(out, 17, maxLumCdM2)
        putU16Le(out, 19, minLum00001)
        putU16Le(out, 21, cll.maxCllNits)
        putU16Le(out, 23, cll.maxFallNits)
        return out
    }

    companion object {
        const val CTA861_HDR_STATIC_INFO_LEN: Int = 25
        const val KEY_HDR_STATIC_INFO_NAME: String = "hdr-static-info"
        private const val HEVC_CODEC_ID: Int = 2
        private const val HEVC_NAL_PREFIX_SEI: Int = 39
        private const val SEI_TYPE_MASTERING_DISPLAY_COLOUR_VOLUME: Int = 137
        private const val SEI_TYPE_CONTENT_LIGHT_LEVEL_INFO: Int = 144

        val DEFAULT_DISPLAY_P3_1000 = Hdr10Cta861StaticMetadata()

        private fun putU16Le(dst: ByteArray, offset: Int, value: Int) {
            dst[offset] = (value and 0xFF).toByte()
            dst[offset + 1] = ((value ushr 8) and 0xFF).toByte()
        }

        private fun readU16Be(src: ByteArray, offset: Int): Int =
            ((src[offset].toInt() and 0xFF) shl 8) or (src[offset + 1].toInt() and 0xFF)

        private fun readU32Be(src: ByteArray, offset: Int): Long =
            ((src[offset].toLong() and 0xFFL) shl 24) or
                ((src[offset + 1].toLong() and 0xFFL) shl 16) or
                ((src[offset + 2].toLong() and 0xFFL) shl 8) or
                (src[offset + 3].toLong() and 0xFFL)

        fun unescapeHevcRbsp(ebsp: ByteArray, start: Int = 0, endExclusive: Int = ebsp.size): ByteArray {
            val len = (endExclusive - start).coerceAtLeast(0)
            val out = ByteArray(len)
            var outIdx = 0
            var zeroCount = 0
            for (i in start until endExclusive) {
                val b = ebsp[i].toInt() and 0xFF
                if (zeroCount == 2 && b == 0x03) {
                    zeroCount = 0
                    continue
                }
                out[outIdx++] = b.toByte()
                if (b == 0x00) {
                    zeroCount += 1
                } else {
                    zeroCount = 0
                }
            }
            return if (outIdx == out.size) out else out.copyOf(outIdx)
        }

        private fun findAnnexBStartCode(data: ByteArray, from: Int): Pair<Int, Int>? {
            var i = from
            while (i + 3 <= data.size) {
                if (data[i] == 0.toByte() && data[i + 1] == 0.toByte() && data[i + 2] == 1.toByte()) {
                    val scBegin = if (i > from && data[i - 1] == 0.toByte()) i - 1 else i
                    return scBegin to (i + 3)
                }
                i += 1
            }
            return null
        }

        fun parseHevcPrefixSei(annexB: ByteArray): ParsedHevcHdrSei {
            val firstSc = findAnnexBStartCode(annexB, 0) ?: return ParsedHevcHdrSei()
            var nalStart = firstSc.second
            var mastering: St2086MasteringDisplay? = null
            var cll: ContentLightLevelInfo? = null

            while (true) {
                val nextSc = findAnnexBStartCode(annexB, nalStart)
                val nalEnd = nextSc?.first ?: annexB.size
                val nalLen = nalEnd - nalStart
                if (nalLen >= 3) {
                    val b0 = annexB[nalStart].toInt() and 0xFF
                    val b1 = annexB[nalStart + 1].toInt() and 0xFF
                    if ((b0 and 0x80) == 0 && (b1 and 0x07) != 0) {
                        val nalType = (b0 ushr 1) and 0x3F
                        if (nalType == HEVC_NAL_PREFIX_SEI) {
                            val rbsp = unescapeHevcRbsp(annexB, nalStart + 2, nalEnd)
                            val parsed = parseSeiRbsp(rbsp)
                            if (parsed.masteringDisplay != null) mastering = parsed.masteringDisplay
                            if (parsed.contentLightLevel != null) cll = parsed.contentLightLevel
                        } else if (nalType < 32) {
                            // Prefix SEI always precedes the first VCL slice NAL of an access unit.
                            break
                        }
                    }
                }
                if (nextSc == null) break
                nalStart = nextSc.second
            }
            return ParsedHevcHdrSei(masteringDisplay = mastering, contentLightLevel = cll)
        }

        private fun parseSeiRbsp(rbsp: ByteArray): ParsedHevcHdrSei {
            var offset = 0
            var mastering: St2086MasteringDisplay? = null
            var cll: ContentLightLevelInfo? = null

            while (offset < rbsp.size) {
                if ((rbsp[offset].toInt() and 0xFF) == 0x80) {
                    var allZeroPadding = true
                    for (j in (offset + 1) until rbsp.size) {
                        if (rbsp[j].toInt() != 0) {
                            allZeroPadding = false
                            break
                        }
                    }
                    if (allZeroPadding) break
                }

                var payloadType = 0
                while (offset < rbsp.size && (rbsp[offset].toInt() and 0xFF) == 0xFF) {
                    payloadType += 255
                    offset += 1
                }
                if (offset >= rbsp.size) break
                payloadType += rbsp[offset].toInt() and 0xFF
                offset += 1

                var payloadSize = 0
                while (offset < rbsp.size && (rbsp[offset].toInt() and 0xFF) == 0xFF) {
                    payloadSize += 255
                    offset += 1
                }
                if (offset >= rbsp.size) break
                payloadSize += rbsp[offset].toInt() and 0xFF
                offset += 1

                if (payloadSize < 0 || offset + payloadSize > rbsp.size) break

                if (payloadType == SEI_TYPE_MASTERING_DISPLAY_COLOUR_VOLUME && payloadSize >= 24) {
                    // SMPTE ST 2086 wire order in H.265 SEI 137: Green, Blue, Red!
                    val gx = readU16Be(rbsp, offset)
                    val gy = readU16Be(rbsp, offset + 2)
                    val bx = readU16Be(rbsp, offset + 4)
                    val by = readU16Be(rbsp, offset + 6)
                    val rx = readU16Be(rbsp, offset + 8)
                    val ry = readU16Be(rbsp, offset + 10)
                    val wx = readU16Be(rbsp, offset + 12)
                    val wy = readU16Be(rbsp, offset + 14)
                    val maxLum = readU32Be(rbsp, offset + 16)
                    val minLum = readU32Be(rbsp, offset + 20)
                    mastering = St2086MasteringDisplay(
                        redX = rx,
                        redY = ry,
                        greenX = gx,
                        greenY = gy,
                        blueX = bx,
                        blueY = by,
                        whitePointX = wx,
                        whitePointY = wy,
                        maxLuminance00001Nits = maxLum,
                        minLuminance00001Nits = minLum
                    )
                } else if (payloadType == SEI_TYPE_CONTENT_LIGHT_LEVEL_INFO && payloadSize >= 4) {
                    val maxCll = readU16Be(rbsp, offset)
                    val maxFall = readU16Be(rbsp, offset + 2)
                    cll = ContentLightLevelInfo(maxCllNits = maxCll, maxFallNits = maxFall)
                }
                offset += payloadSize
            }
            return ParsedHevcHdrSei(masteringDisplay = mastering, contentLightLevel = cll)
        }

        fun fromHevcPayloadOrDefault(annexB: ByteArray): Hdr10Cta861StaticMetadata {
            val parsed = parseHevcPrefixSei(annexB)
            val mastering = parsed.masteringDisplay?.takeIf {
                it.maxLuminance00001Nits > 0L || it.redX > 0 || it.greenX > 0 || it.blueX > 0
            } ?: St2086MasteringDisplay.DEFAULT_DISPLAY_P3_1000
            val cll = parsed.contentLightLevel?.takeIf {
                it.maxCllNits > 0 || it.maxFallNits > 0
            } ?: ContentLightLevelInfo.DEFAULT_1000_400
            return Hdr10Cta861StaticMetadata(mastering = mastering, cll = cll)
        }

        /**
         * Resolves the 25-byte CTA-861.3 `"hdr-static-info"` buffer strictly for PQ HDR10
         * (`COLOR_TRANSFER_ST2084`), returning `null` for all SDR / non-PQ color transfers.
         */
        fun resolveForConfigKey(key: VideoCodecConfigKey, idrPayload: ByteArray?): ByteArray? {
            if (key.colorTransfer != VideoColorSpaceSpec.COLOR_TRANSFER_ST2084) {
                return null
            }
            val meta = if (key.codecId == HEVC_CODEC_ID && idrPayload != null && idrPayload.isNotEmpty()) {
                fromHevcPayloadOrDefault(idrPayload)
            } else {
                DEFAULT_DISPLAY_P3_1000
            }
            return meta.encodeCta861Type1()
        }

        /**
         * Attaches `KEY_HDR_STATIC_INFO` (`"hdr-static-info"`) 25-byte `ByteBuffer` ONLY when
         * [colorTransfer] is `COLOR_TRANSFER_ST2084` (strictly omitted for SDR / HLG / Linear).
         */
        inline fun applyToFormatIfPq(
            colorTransfer: Int,
            hdrStaticInfo: ByteArray?,
            setByteBuffer: (key: String, buffer: ByteBuffer) -> Unit
        ): Boolean {
            if (colorTransfer != VideoColorSpaceSpec.COLOR_TRANSFER_ST2084) {
                return false
            }
            val bytes = if (hdrStaticInfo != null && hdrStaticInfo.size == CTA861_HDR_STATIC_INFO_LEN) {
                hdrStaticInfo.copyOf()
            } else {
                DEFAULT_DISPLAY_P3_1000.encodeCta861Type1()
            }
            setByteBuffer(KEY_HDR_STATIC_INFO_NAME, ByteBuffer.wrap(bytes))
            return true
        }
    }
}

/**
 * Pure JVM-testable reusable StillFrame bitmap slot coordinator that protects BOTH the currently
 * displayed bitmap (`displayed`) AND any decoded-but-unposted/in-flight bitmap (`pending`) from
 * `inBitmap` overwrite races.
 */
internal class StillBitmapPoolTracker<B : Any>(capacity: Int = 3) {
    private val slots = arrayOfNulls<Any>(capacity.coerceAtLeast(2))
    private var displayed: B? = null
    private var pending: B? = null
    private var latestPendingSeq: Long = 0L
    @Volatile
    var visibleSeq: Long = 0L
        private set
    private var nextCursor: Int = 0

    data class ReusableSlot<B : Any>(
        val slotIndex: Int,
        val reusable: B?
    )

    @Suppress("UNCHECKED_CAST")
    @Synchronized
    fun selectSlotForDecode(isReusable: (B) -> Boolean): ReusableSlot<B> {
        val count = slots.size
        for (offset in 0 until count) {
            val i = (nextCursor + offset) % count
            val candidate = slots[i] as B?
            if (candidate != null && candidate !== displayed && candidate !== pending && isReusable(candidate)) {
                return ReusableSlot(slotIndex = i, reusable = candidate)
            }
        }
        for (offset in 0 until count) {
            val i = (nextCursor + offset) % count
            val candidate = slots[i] as B?
            if (candidate == null || (candidate !== displayed && candidate !== pending)) {
                return ReusableSlot(slotIndex = i, reusable = null)
            }
        }
        return ReusableSlot(slotIndex = -1, reusable = null)
    }

    @Synchronized
    fun commitDecodedPending(slotIndex: Int, bitmap: B): Long {
        if (slotIndex in slots.indices) {
            slots[slotIndex] = bitmap
            nextCursor = (slotIndex + 1) % slots.size
        }
        latestPendingSeq += 1L
        pending = bitmap
        return latestPendingSeq
    }

    /**
     * Atomically promotes [bitmap] to [displayed] only if [seq] is still the latest pending frame.
     * Returns `false` if a newer still frame superseded it or the pool was cleared, preventing
     * stale main-thread runnables from binding a recycled/reused slot to `ImageView`.
     */
    @Synchronized
    fun tryMarkDisplayed(seq: Long, bitmap: B): Boolean {
        if (seq != latestPendingSeq || pending !== bitmap) {
            return false
        }
        displayed = bitmap
        visibleSeq = seq
        pending = null
        return true
    }

    @Synchronized
    fun tryHide(seq: Long): Boolean {
        if (seq == 0L || visibleSeq != seq) return false
        visibleSeq = 0L
        return true
    }

    @Synchronized
    fun clearPendingIf(seq: Long, bitmap: B) {
        if (seq == latestPendingSeq && pending === bitmap) {
            pending = null
        }
    }

    @Synchronized
    fun clearAll() {
        latestPendingSeq += 1L
        displayed = null
        visibleSeq = 0L
        pending = null
        nextCursor = 0
        for (i in slots.indices) {
            slots[i] = null
        }
    }

    /**
     * Drops every idle pooled bitmap reference (excluding currently [displayed] and in-flight
     * [pending] bitmaps) without calling `.recycle()`, safe for HWUI RenderThread.
     */
    @Synchronized
    fun evictUnused(): Int {
        var evicted = 0
        for (i in slots.indices) {
            val candidate = slots[i]
            if (candidate != null && candidate !== displayed && candidate !== pending) {
                slots[i] = null
                evicted += 1
            }
        }
        return evicted
    }

    /**
     * When the still overlay is hidden (`stillVisible == false`), drops [displayed] and evicts
     * every non-pending pooled bitmap reference cleanly without calling `.recycle()`, reclaiming
     * 62-100 MB of 4K ARGB_8888 still buffers during sustained unlocked NDK streaming or memory trim.
     */
    @Synchronized
    fun evictAllIfNotDisplayed(stillVisible: Boolean): Int {
        if (stillVisible) {
            return evictUnused()
        }
        displayed = null
        var evicted = 0
        for (i in slots.indices) {
            val candidate = slots[i]
            if (candidate != null && candidate !== pending) {
                slots[i] = null
                evicted += 1
            }
        }
        return evicted
    }

    @Synchronized
    fun pooledCount(): Int {
        var count = 0
        for (i in slots.indices) {
            if (slots[i] != null) count += 1
        }
        return count
    }
}

/**
 * Pure JVM-testable wakeup gate for Kotlin `MediaCodec` fallback `onOutputBufferAvailable`:
 * only posts `onVideoFrameRendered` onto the Android Main thread on the first rendered frame,
 * a resolution/orientation size change, or an active host/display/rotation switch transition —
 * eliminating 120Hz main-thread Handler posts during steady motion!
 */
internal fun shouldPostKotlinFrameRenderedToMain(
    isFirstFrame: Boolean,
    sizeChanged: Boolean,
    transitionActive: Boolean
): Boolean = isFirstFrame || sizeChanged || transitionActive

/**
 * Pure Kotlin state tracker guarding the 250ms crisp still overlay against stale frames:
 * rejects still frames whose dimensions mismatch active video, whose gopId is behind
 * the latest video GOP, whose frameId is older than the latest motion frame in the same GOP,
 * or whose generation has been superseded by a newer video frame.
 */
internal class StillFrameGuard {
    @Volatile
    var hasVideoFrame: Boolean = false
        private set
    @Volatile
    var latestVideoGopId: Int = 0
        private set
    @Volatile
    var latestVideoFrameId: Int = 0
        private set
    @Volatile
    var activeWidth: Int = 0
        private set
    @Volatile
    var activeHeight: Int = 0
        private set
    @Volatile
    var videoGeneration: Long = 0L
        private set

    @Synchronized
    fun onVideoFrame(gopId: Int, frameId: Int, width: Int, height: Int): Long {
        if (!hasVideoFrame) {
            latestVideoGopId = gopId
            latestVideoFrameId = frameId
            hasVideoFrame = true
        } else {
            val incomingGop = gopId.toUInt()
            val currentGop = latestVideoGopId.toUInt()
            if (incomingGop > currentGop ||
                (incomingGop == currentGop && frameId.toUInt() >= latestVideoFrameId.toUInt())
            ) {
                latestVideoGopId = gopId
                latestVideoFrameId = frameId
            }
        }
        if (width > 0 && height > 0) {
            activeWidth = width
            activeHeight = height
        }
        videoGeneration += 1L
        return videoGeneration
    }

    @Synchronized
    fun onCodecReleased(): Long {
        activeWidth = 0
        activeHeight = 0
        videoGeneration += 1L
        return videoGeneration
    }

    /**
     * Synchronously invalidates any in-flight still decode when the still overlay is cleared
     * (e.g. host switch or lock-screen unlock) without discarding active video dimensions.
     */
    @Synchronized
    fun onStillCleared(): Long {
        videoGeneration += 1L
        return videoGeneration
    }

    /**
     * Resets video-dimension and GOP/frame ordering baselines when entering a host-driven
     * secure-desktop still stream (Windows Winlogon lock screen or UAC SecurePrompt), where
     * `LockGdiPump` may cap resolution (e.g. 1080p on a 4K monitor) and emit independent still
     * sequence numbers while live desktop video capture is paused.
     */
    @Synchronized
    fun onSecureDesktopStillModeEntered(): Long {
        hasVideoFrame = false
        latestVideoGopId = 0
        latestVideoFrameId = 0
        activeWidth = 0
        activeHeight = 0
        videoGeneration += 1L
        return videoGeneration
    }

    @Synchronized
    fun isGenerationCurrent(expectedGeneration: Long, activeGuard: StillFrameGuard? = this): Boolean =
        activeGuard === this && expectedGeneration == videoGeneration

    @Synchronized
    fun onOverlayCleared(): Long {
        videoGeneration += 1L
        return videoGeneration
    }

    @Synchronized
    fun shouldAcceptStillFrame(
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        expectedGeneration: Long = videoGeneration
    ): Boolean {
        if (expectedGeneration != videoGeneration) return false
        if (width <= 0 || height <= 0) return false
        if (activeWidth > 0 && activeHeight > 0 && (width != activeWidth || height != activeHeight)) {
            return false
        }
        if (hasVideoFrame) {
            val stillGop = gopId.toUInt()
            val latestGop = latestVideoGopId.toUInt()
            if (stillGop < latestGop) return false
            if (stillGop == latestGop && frameId.toUInt() < latestVideoFrameId.toUInt()) {
                return false
            }
        }
        return true
    }

    @Synchronized
    fun snapshotIfAccepted(gopId: Int, frameId: Int, width: Int, height: Int): Long? {
        val gen = videoGeneration
        return if (shouldAcceptStillFrame(gopId, frameId, width, height, gen)) gen else null
    }
}

internal data class PendingVideoFrame(
    val ptsUs: Long,
    val isKeyframe: Boolean,
    val payload: ByteArray,
    val renderEpoch: Long = 0L,
    val keyframeReceivedNs: Long = 0L,
    val isDisposable: Boolean = false,
    val receivedAtNs: Long = 0L
)

/** Decode-thread only. Associate a release with its exact input even when the next display
 * restarts presentation timestamps while the previous display still has buffers in flight.
 */
internal class KotlinCodecOutputs {
    data class Frame(
        val ptsUs: Long,
        val gopStartNs: Long,
        val renderEpoch: Long,
        val receivedAtNs: Long = 0L
    )

    private val inFlight = ArrayDeque<Frame>(32)
    private var gopStartNs = 0L

    val inFlightCount: Int
        get() = inFlight.size

    fun register(frame: PendingVideoFrame): Long {
        if (frame.isKeyframe) gopStartNs = frame.keyframeReceivedNs
        var ptsUs = frame.ptsUs
        while (inFlight.any { it.ptsUs == ptsUs }) ptsUs++
        if (inFlight.size == 32) inFlight.removeFirst()
        inFlight.addLast(Frame(ptsUs, gopStartNs, frame.renderEpoch, frame.receivedAtNs))
        return ptsUs
    }

    fun takeForRendering(ptsUs: Long, currentEpoch: Long): Frame? {
        val index = inFlight.indexOfFirst { it.ptsUs == ptsUs }
        if (index < 0) return null
        return inFlight.removeAt(index).takeIf { it.renderEpoch == currentEpoch }
    }

    fun clear() {
        inFlight.clear()
        gopStartNs = 0L
    }
}

internal enum class InputBufferDrainOutcome {
    QUEUED,
    SKIPPED_DISPOSABLE,
    RESET_GOP_REQUEST_KEYFRAME
}

/**
 * Pure JVM-testable input feeding guard for `FrameSurfacePresenter.drainInputQueueLocked()`:
 * - Copies & queues payload when [inputBuffer] is non-null and large enough.
 * - When [inputBuffer] is null or undersized, returns the empty buffer cleanly:
 *   - For keyframes or reference P-frames (`isKeyframe || !isDisposable`), clears [pendingFrames],
 *     resets [continuityGate], and invokes [onRequestKeyframe] so GOP continuity is never silently
 *     corrupted.
 *   - For purely disposable non-keyframes (`isDisposable && !isKeyframe`), preserves GOP continuity.
 */
internal inline fun feedCodecInputBuffer(
    frame: PendingVideoFrame,
    inputBuffer: java.nio.ByteBuffer?,
    pendingFrames: BoundedVideoFrameQueue,
    continuityGate: KotlinVideoContinuityGate,
    queuePayload: (payloadSize: Int, isKeyframe: Boolean) -> Unit,
    queueEmptyInput: (ptsUs: Long) -> Unit,
    onRequestKeyframe: () -> Unit
): InputBufferDrainOutcome {
    if (inputBuffer != null && inputBuffer.capacity() >= frame.payload.size) {
        inputBuffer.clear()
        inputBuffer.put(frame.payload)
        queuePayload(frame.payload.size, frame.isKeyframe)
        return InputBufferDrainOutcome.QUEUED
    }
    queueEmptyInput(frame.ptsUs)
    if (!frame.isDisposable || frame.isKeyframe) {
        pendingFrames.clear()
        continuityGate.reset()
        onRequestKeyframe()
        return InputBufferDrainOutcome.RESET_GOP_REQUEST_KEYFRAME
    }
    return InputBufferDrainOutcome.SKIPPED_DISPOSABLE
}

/**
 * Pure JVM-testable stale decoded output shedding gate: only drops already-decoded display
 * buffers (never encoded reference P-frames before decode, and never the first frame of an epoch)
 * when decoded/in-flight backlog exceeds 2 frames and age exceeds the active playout budget.
 */
internal fun shouldDropDecodedOutputForCatchup(
    pacer: AdaptivePlayoutPacer,
    firstFrameAlreadyRendered: Boolean,
    backlogFrames: Int,
    frameAgeMs: Int
): Boolean = firstFrameAlreadyRendered && pacer.shouldDropStaleDecodedFrame(backlogFrames, frameAgeMs)

/**
 * Pure JVM-testable epoch gate ensuring `FrameSurfacePresenter.onFirstFrameRendered` fires ONLY
 * after a real decoded output buffer is rendered (`releaseOutputBuffer(index, true)`) or a still
 * bitmap is actually decoded & bound visible — and never from stale frames belonging to a prior
 * session/host epoch.
 */
internal class KotlinFirstFrameTracker {
    @Volatile
    private var epoch: Long = 0L

    @Volatile
    private var firstFrameNotifiedForEpoch: Boolean = false

    val currentEpoch: Long
        get() = epoch

    @Synchronized
    fun resetForNewSession(): Long {
        epoch += 1L
        firstFrameNotifiedForEpoch = false
        return epoch
    }

    fun isEpochCurrent(candidateEpoch: Long): Boolean = candidateEpoch == epoch

    @Synchronized
    fun hasRendered(candidateEpoch: Long): Boolean =
        candidateEpoch == epoch && firstFrameNotifiedForEpoch

    @Synchronized
    fun tryMarkRendered(candidateEpoch: Long, outputActuallyRendered: Boolean): Boolean {
        if (!outputActuallyRendered || candidateEpoch != epoch) return false
        if (firstFrameNotifiedForEpoch) return false
        firstFrameNotifiedForEpoch = true
        return true
    }
}

internal enum class EnqueueResult {
    ENQUEUED,
    DROPPED_DISPOSABLE,
    OVERFLOW_NEEDS_KEYFRAME
}

internal enum class VideoContinuityDecision {
    ACCEPT,
    DROP_WAIT_KEYFRAME,
    REQUEST_KEYFRAME
}

/**
 * Pure JVM-testable IPPP continuity gate for the Kotlin MediaCodec fallback path:
 * enforces strict `frameGap == 1u` unless every skipped intermediate frame ID in the active GOP
 * was explicitly recorded as a locally skipped disposable non-reference frame.
 */
internal class KotlinVideoContinuityGate {
    private var waitingForKeyframe: Boolean = true
    private var hasAcceptedFrame: Boolean = false
    private var lastAcceptedGopId: Int = 0
    private var lastAcceptedFrameId: Int = 0
    private var skippedDisposablesGopId: Int = 0
    private val skippedDisposableFrames = HashSet<UInt>()

    val isWaitingForKeyframe: Boolean
        get() = waitingForKeyframe

    fun reset() {
        waitingForKeyframe = true
        hasAcceptedFrame = false
        lastAcceptedGopId = 0
        lastAcceptedFrameId = 0
        skippedDisposablesGopId = 0
        skippedDisposableFrames.clear()
    }

    fun recordSkippedDisposable(gopId: Int, frameId: Int) {
        if (!hasAcceptedFrame || gopId != lastAcceptedGopId) return
        if (skippedDisposablesGopId != gopId) {
            skippedDisposableFrames.clear()
            skippedDisposablesGopId = gopId
        }
        if (skippedDisposableFrames.size >= 16) {
            skippedDisposableFrames.clear()
        }
        skippedDisposableFrames.add(frameId.toUInt())
    }

    fun evaluate(gopId: Int, frameId: Int, flags: Int): VideoContinuityDecision {
        val isKeyframe = (flags and VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME) != 0
        if (isKeyframe) {
            waitingForKeyframe = false
            hasAcceptedFrame = true
            lastAcceptedGopId = gopId
            lastAcceptedFrameId = frameId
            skippedDisposablesGopId = gopId
            skippedDisposableFrames.clear()
            return VideoContinuityDecision.ACCEPT
        }
        if (waitingForKeyframe) {
            return VideoContinuityDecision.DROP_WAIT_KEYFRAME
        }
        if (!hasAcceptedFrame || gopId != lastAcceptedGopId) {
            waitingForKeyframe = true
            hasAcceptedFrame = false
            skippedDisposableFrames.clear()
            return VideoContinuityDecision.REQUEST_KEYFRAME
        }

        val currentId = frameId.toUInt()
        val prevId = lastAcceptedFrameId.toUInt()
        val frameGap = currentId - prevId
        if (frameGap == 1u) {
            lastAcceptedFrameId = frameId
            pruneSkippedUpTo(currentId)
            return VideoContinuityDecision.ACCEPT
        }

        if (frameGap in 2u..4u && skippedDisposablesGopId == gopId) {
            var allConfirmedDisposable = true
            var cursor = prevId + 1u
            while (cursor != currentId) {
                if (cursor !in skippedDisposableFrames) {
                    allConfirmedDisposable = false
                    break
                }
                cursor += 1u
            }
            if (allConfirmedDisposable) {
                lastAcceptedFrameId = frameId
                pruneSkippedUpTo(currentId)
                return VideoContinuityDecision.ACCEPT
            }
        }

        waitingForKeyframe = true
        hasAcceptedFrame = false
        skippedDisposableFrames.clear()
        return VideoContinuityDecision.REQUEST_KEYFRAME
    }

    private fun pruneSkippedUpTo(currentId: UInt) {
        if (skippedDisposableFrames.isEmpty()) return
        val iter = skippedDisposableFrames.iterator()
        while (iter.hasNext()) {
            val id = iter.next()
            if ((currentId - id) < 0x8000_0000u) {
                iter.remove()
            }
        }
    }
}

data class PreviewSnapshotTarget(
    val hostId: String,
    val displayId: String
)

internal object PreviewSnapshotScopeGuard {
    fun matches(origin: PreviewSnapshotTarget?, current: PreviewSnapshotTarget?): Boolean {
        if (origin == null || current == null) return false
        return origin.hostId.isNotBlank() &&
            origin.hostId == current.hostId &&
            origin.displayId == current.displayId
    }
}

/**
 * Bounded input queue for asynchronous MediaCodec feeding with strict IPPP reference safety.
 */
internal class BoundedVideoFrameQueue(
    private val maxFrames: Int = 8,
    private val ultraLowLatencyMaxFrames: Int = ULTRA_LOW_LATENCY_MAX_FRAMES
) {
    companion object {
        const val ULTRA_LOW_LATENCY_MAX_FRAMES: Int = 2
    }

    @Volatile
    var ultraLowLatencyMode: Boolean = false

    val effectiveMaxFrames: Int
        get() = if (ultraLowLatencyMode) minOf(maxFrames, ultraLowLatencyMaxFrames) else maxFrames

    private val deque = ArrayDeque<PendingVideoFrame>(maxFrames + 1)

    val size: Int
        get() = deque.size

    fun isEmpty(): Boolean = deque.isEmpty()

    fun clear() {
        deque.clear()
    }

    fun enqueue(frame: PendingVideoFrame): EnqueueResult {
        if (frame.isKeyframe) {
            deque.clear()
            deque.addLast(frame)
            return EnqueueResult.ENQUEUED
        }
        val limit = effectiveMaxFrames.coerceAtLeast(1)
        while (deque.size >= limit) {
            val disposableIdx = deque.indexOfFirst { it.isDisposable && !it.isKeyframe }
            if (disposableIdx >= 0) {
                deque.removeAt(disposableIdx)
            } else if (frame.isDisposable) {
                return EnqueueResult.DROPPED_DISPOSABLE
            } else {
                deque.clear()
                return EnqueueResult.OVERFLOW_NEEDS_KEYFRAME
            }
        }
        deque.addLast(frame)
        return EnqueueResult.ENQUEUED
    }

    fun pollFirst(): PendingVideoFrame? = deque.removeFirstOrNull()
}

internal data class VideoFallbackAction<S>(
    val shouldDetachNdk: Boolean,
    val surfaceToReattachToKotlin: S?
)

/**
 * Pure JVM-testable gate deciding whether an incoming `StillFrame` should cover `SurfaceView`:
 * - Kotlin MediaCodec path (`!ndkActive`): allowed (`onVideoFrame` updates `StillFrameGuard`
 *   synchronously per frame).
 * - NDK Zero-GC path (`ndkActive`): ONLY allowed when the remote host is locked (Windows Winlogon
 *   lock screen) OR actively capturing a Windows UAC Secure Desktop (`DesktopState::SecurePrompt`
 *   with `canCaptureSecureDesktop == true`). Normal unlocked desktop streaming renders directly on
 *   the HWC `SurfaceView` without 250ms-polled `ImageView` overlays.
 */
internal fun shouldAcceptStillOverlay(
    ndkActive: Boolean,
    isRemoteLocked: Boolean,
    isSecurePromptCaptureActive: Boolean = false
): Boolean = !ndkActive || isRemoteLocked || isSecurePromptCaptureActive

internal class PendingLockedStillFrame(
    val guard: StillFrameGuard,
    val gopId: Int,
    val frameId: Int,
    val width: Int,
    val height: Int,
    val payload: ByteArray
)

/**
 * Connection-scoped 1-frame stash for a `StillFrame` that arrives on an independent QUIC UniStream
 * in NDK mode before `DesktopStateV2(Locked|PreLogon)` drains on the main thread and flips
 * `remoteLockedFlag=true`. Cleared on any accepted video frame, host switch, disconnect, or
 * `Interactive` transition so unlocked NDK HWC video is never covered by a stale still.
 */
internal class PendingLockedStillBuffer {
    private var pending: PendingLockedStillFrame? = null

    @Synchronized
    fun stash(
        guard: StillFrameGuard,
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        payload: ByteArray
    ) {
        pending = PendingLockedStillFrame(guard, gopId, frameId, width, height, payload)
    }

    @Synchronized
    fun takeForGuard(activeGuard: StillFrameGuard?): PendingLockedStillFrame? {
        val current = pending ?: return null
        pending = null
        return current.takeIf { activeGuard != null && it.guard === activeGuard }
    }

    @Synchronized
    fun clear() {
        pending = null
    }
}

/**
 * Pure JVM-testable, thread-safe state machine coordinating Surface ownership between
 * the NDK Zero-GC AMediaCodec path and the Kotlin [FrameSurfacePresenter] fallback path.
 */
internal class VideoDecodeRouteState<S : Any> {
    @Volatile
    var ndkActive: Boolean = false
        private set

    @Volatile
    var activeSurface: S? = null
        private set

    @Volatile
    var boundHostId: String? = null
        private set

    @Volatile
    var boundGeneration: Int? = null
        private set

    /**
     * Returns `true` ONLY when NDK currently holds [surface] for the exact `(hostId, generation)`
     * connection lease. Any generation bump or host switch invalidates the lease immediately.
     */
    @Synchronized
    fun isBoundTo(surface: S?, hostId: String?, generation: Int?): Boolean =
        surface != null &&
            ndkActive &&
            activeSurface === surface &&
            boundHostId == hostId &&
            boundGeneration == generation

    @Synchronized
    fun onSurfaceAvailable(
        surface: S,
        tryAttachNdk: Boolean,
        hostId: String? = null,
        generation: Int? = null,
        attachNdk: (S) -> Boolean
    ): Boolean {
        if (tryAttachNdk &&
            ndkActive &&
            activeSurface === surface &&
            boundHostId == hostId &&
            boundGeneration == generation
        ) {
            return true
        }
        activeSurface = surface
        if (tryAttachNdk && attachNdk(surface)) {
            ndkActive = true
            boundHostId = hostId
            boundGeneration = generation
            return true
        }
        ndkActive = false
        boundHostId = null
        boundGeneration = null
        return false
    }

    @Synchronized
    fun onSurfaceDestroyed(): Boolean {
        activeSurface = null
        val wasNdk = ndkActive
        ndkActive = false
        boundHostId = null
        boundGeneration = null
        return wasNdk
    }

    @Synchronized
    fun onDisconnected(): Boolean {
        val wasNdk = ndkActive
        ndkActive = false
        boundHostId = null
        boundGeneration = null
        return wasNdk
    }

    @Synchronized
    fun onKotlinVideoFrame(isSurfaceValid: (S) -> Boolean): VideoFallbackAction<S> {
        if (!ndkActive) {
            return VideoFallbackAction(shouldDetachNdk = false, surfaceToReattachToKotlin = null)
        }
        ndkActive = false
        boundHostId = null
        boundGeneration = null
        val surf = activeSurface?.takeIf(isSurfaceValid)
        return VideoFallbackAction(shouldDetachNdk = true, surfaceToReattachToKotlin = surf)
    }

    /**
     * Atomically transitions [ndkActive] and the `(boundHostId, boundGeneration)` lease across a
     * host switch so Tokio `onSlotVideoFrame` callbacks cannot observe an intermediate
     * `ndkActive == false` window while the incoming slot has already attached the NDK surface and
     * resumed video.
     */
    @Synchronized
    fun <R> withHostSwitchTransition(
        surface: S?,
        isSurfaceValid: (S) -> Boolean,
        resolveBinding: ((R) -> Pair<String?, Int?>)? = null,
        performSwitch: () -> Pair<R, Boolean>
    ): R {
        ndkActive = false
        boundHostId = null
        boundGeneration = null
        val (result, attachedNdk) = performSwitch()
        if (surface != null && isSurfaceValid(surface)) {
            activeSurface = surface
            ndkActive = attachedNdk
            if (attachedNdk && resolveBinding != null) {
                val (hostId, generation) = resolveBinding(result)
                boundHostId = hostId
                boundGeneration = generation
            }
        } else {
            ndkActive = false
        }
        return result
    }
}

/**
 * Pure JVM-testable synchronous worker-thread drain helper used by [FrameSurfacePresenter] to
 * guarantee `MediaCodec.stop()/release()` finishes before `surfaceDestroyed()` returns or NDK
 * `AMediaCodec` claims the same `Surface` BufferQueue (avoiding `-EBUSY` and self-deadlock).
 */
internal class SynchronousDrainExecutor(
    private val isOnWorkerThread: () -> Boolean,
    private val postWork: (Runnable) -> Boolean
) {
    fun runSync(timeoutMs: Long = 500L, block: () -> Unit): Boolean {
        if (isOnWorkerThread()) {
            block()
            return true
        }
        val latch = CountDownLatch(1)
        val posted = postWork(
            Runnable {
                try {
                    block()
                } finally {
                    latch.countDown()
                }
            }
        )
        if (!posted) return false
        return try {
            latch.await(timeoutMs, TimeUnit.MILLISECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
    }
}

/**
 * Pure JVM-testable MediaCodec create -> configure -> start helper guaranteeing the newly created
 * decoder instance is ALWAYS released if every `configure()` attempt or `start()` throws.
 */
internal inline fun <T> configureAndStartCodecWithCleanup(
    create: () -> T,
    attemptCount: Int = 3,
    configureAttempt: (T, attemptIndex: Int) -> Boolean,
    start: (T) -> Unit,
    release: (T) -> Unit
): T? {
    val mc = try {
        create()
    } catch (_: Throwable) {
        return null
    }
    return try {
        var configured = false
        var lastErr: Throwable? = null
        for (attempt in 0 until attemptCount) {
            try {
                if (configureAttempt(mc, attempt)) {
                    configured = true
                    break
                }
            } catch (t: Throwable) {
                lastErr = t
            }
        }
        if (!configured) {
            throw lastErr ?: IllegalStateException("MediaCodec configure failed")
        }
        start(mc)
        mc
    } catch (_: Throwable) {
        try {
            release(mc)
        } catch (_: Throwable) {
        }
        null
    }
}

/**
 * Computes aspect-preserving preview thumbnail dimensions scaled to at most [maxWidth] px wide.
 */
internal fun computePreviewSnapshotSize(
    videoWidth: Int,
    videoHeight: Int,
    maxWidth: Int = 480
): Pair<Int, Int> {
    if (videoWidth <= 0 || videoHeight <= 0 || maxWidth <= 0) return 0 to 0
    if (videoWidth <= maxWidth) return videoWidth to videoHeight
    val scaledHeight = ((videoHeight.toLong() * maxWidth.toLong()) / videoWidth.toLong())
        .toInt()
        .coerceAtLeast(1)
    return maxWidth to scaledHeight
}

/**
 * Quantizes requested stream cadence onto discrete LTPO OLED refresh buckets (`30/60/90/120Hz`),
 * or `0f` to release surface frame-rate pinning on static/idle frames so LTPO panels drop cleanly
 * without judder.
 */
internal fun quantizeSurfaceFrameRateHz(refreshHz: Float): Float {
    if (!refreshHz.isFinite() || refreshHz <= 0f) return 0f
    return when {
        refreshHz <= 36f -> 30f
        refreshHz <= 72f -> 60f
        refreshHz <= 100f -> 90f
        else -> 120f
    }
}

/**
 * Computes safe `KEY_MAX_WIDTH` / `KEY_MAX_HEIGHT` bounds for Android MediaCodec Adaptive Playback
 * so in-place DRS resolution scaling never tears down & blackouts the hardware decoder.
 */
internal fun computeAdaptiveMaxDimensions(width: Int, height: Int): Pair<Int, Int> {
    val maxW = maxOf(width.coerceAtLeast(16), 1920)
    val maxH = maxOf(height.coerceAtLeast(16), 1080)
    return maxW to maxH
}

/**
 * API 29-safe helper applying refresh rate hint to a Surface:
 * - `refreshHz <= 0f`: releases pinning (`0f / FRAME_RATE_COMPATIBILITY_DEFAULT`) on idle so LTPO OLEDs
 *   drop refresh rate cleanly without judder.
 * - `refreshHz > 0f`: aligns with real stream cadence (`30/60/90/120Hz`) instead of clamping to `[60, 120]`.
 * - API 31+ (Android 12+): uses `CHANGE_FRAME_RATE_ALWAYS` for active cadence, `CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS` on idle release.
 * - API 30 (Android 11): uses 2-arg `Surface.setFrameRate`.
 * - API 29 (Android 10): no-op (window `preferredDisplayModeId` / `preferredRefreshRate` handles it).
 */
internal fun applySurfaceFrameRate(surface: Surface?, refreshHz: Float) {
    if (surface == null || !surface.isValid) return
    val quantized = quantizeSurfaceFrameRateHz(refreshHz)
    try {
        if (quantized <= 0f) {
            when {
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
                    surface.setFrameRate(
                        0f,
                        Surface.FRAME_RATE_COMPATIBILITY_DEFAULT,
                        Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS
                    )
                }
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.R -> {
                    surface.setFrameRate(
                        0f,
                        Surface.FRAME_RATE_COMPATIBILITY_DEFAULT
                    )
                }
            }
            return
        }
        when {
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
                surface.setFrameRate(
                    quantized,
                    Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                    Surface.CHANGE_FRAME_RATE_ALWAYS
                )
            }
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.R -> {
                surface.setFrameRate(
                    quantized,
                    Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE
                )
            }
        }
    } catch (_: Throwable) {
    }
}

/**
 * Unified 2-layer zero-copy presenter (MIT Axiomatic Convergence):
 * 1) VideoStream: Asynchronous MediaCodec.Callback directly bound to SurfaceView
 *    (zero GPU copy, immediate releaseOutputBuffer, low-latency vendor flags, keyed on
 *    `(width, height, codecId, isTenBit, isChroma444)`).
 * 2) BitmapOverlay: Crisp 4:4:4 lossless still frame overlay decoded off the video thread
 *    with a double-buffered reusable `inBitmap` pool to eliminate 8-16MB GC churn,
 *    and unified `StillFrameGuard` + live stats hooks supporting both Kotlin MediaCodec and
 *    Wave 1 NDK Zero-GC telemetry seamlessly.
 */
internal class FrameSurfacePresenter(
    private val stillOverlayView: ImageView,
    private val onStatsUpdate: (fps: Int, width: Int, height: Int, stillActive: Boolean) -> Unit,
    private val onRequestKeyframe: () -> Unit,
    private val onVideoSizeChanged: (width: Int, height: Int) -> Unit = { _, _ -> },
    private val onPreviewBitmapReady: ((Bitmap) -> Unit)? = null,
    private val surfaceView: SurfaceView? = null,
    private val onPreviewSnapshot: ((Bitmap) -> Unit)? = onPreviewBitmapReady,
    initialTargetRefreshHz: Float = 60f,
    private val previewTargetProvider: (() -> PreviewSnapshotTarget?)? = null,
    private val onScopedPreviewSnapshot: ((hostId: String, displayId: String, bitmap: Bitmap) -> Unit)? = null,
    private val onFirstFrameRendered: (() -> Unit)? = null,
    private val onVideoFrameRendered: ((width: Int, height: Int, gopStartNs: Long) -> Unit)? = null
) {
    companion object {
        private const val PREVIEW_SNAPSHOT_INTERVAL_MS = 15_000L
        private const val PREVIEW_SNAPSHOT_MAX_WIDTH = 480
        internal const val SURFACE_DRAIN_TIMEOUT_MS = 500L
        private const val NDK_STILL_EVICT_FRAMES = 120
        private const val NDK_STILL_EVICT_MS = 15_000L
        private const val LTPO_IDLE_RELEASE_MS = 1_500L
        // Numeric equivalent of ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW (10), deprecated in
        // API 34 in favor of TRIM_MEMORY_UI_HIDDEN (20) / TRIM_MEMORY_BACKGROUND (40). Retaining
        // threshold 10 preserves foreground low-memory trimming on Android <= 13 while also
        // handling API 34+ TRIM_MEMORY_UI_HIDDEN / TRIM_MEMORY_BACKGROUND without -Werror deprecation.
        private const val TRIM_MEMORY_PRESSURE_THRESHOLD = 10
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private val decodeThread = HandlerThread("vela-decode").apply { start() }
    private val decodeHandler = Handler(decodeThread.looper)
    private val decodeSyncExecutor = SynchronousDrainExecutor(
        isOnWorkerThread = { Looper.myLooper() === decodeThread.looper },
        postWork = { runnable -> decodeHandler.post(runnable) }
    )
    private val previewCopyThread = HandlerThread("vela-preview-copy", android.os.Process.THREAD_PRIORITY_BACKGROUND).apply { start() }
    private val previewCopyHandler = Handler(previewCopyThread.looper)
    private val stillExecutor = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "vela-still").apply {
            priority = Thread.MIN_PRIORITY
            isDaemon = true
        }
    }

    @Volatile
    private var surface: Surface? = null
    @Volatile
    private var targetRefreshHz: Float = quantizeSurfaceFrameRateHz(initialTargetRefreshHz.coerceIn(30f, 120f))
    @Volatile
    private var appliedSurfaceFrameRateHz: Float = -1f
    @Volatile
    var ultraLowLatencyMode: Boolean = false
        private set
    @Volatile
    private var negotiatedColorSpace: VideoColorSpaceSpec = VideoColorSpaceSpec()
    @Volatile
    private var codec: MediaCodec? = null
    private var codecSessionId: Long = 0L
    private var configuredKey: VideoCodecConfigKey? = null
    private var configuredHdrStaticInfo: ByteArray? = null
    private var configuredAdaptiveMaxWidth: Int = 0
    private var configuredAdaptiveMaxHeight: Int = 0
    private val continuityGate = KotlinVideoContinuityGate()
    private val playoutPacer = AdaptivePlayoutPacer(initialTargetRefreshHz.roundToInt())
    private val ltpoIdleReleaseRunnable = Runnable {
        if (released.get()) return@Runnable
        val s = surface
        if (s != null && s.isValid && appliedSurfaceFrameRateHz != 0f) {
            appliedSurfaceFrameRateHz = 0f
            applySurfaceFrameRate(s, 0f)
        }
    }
    private val videoSizeLock = Any()
    private var lastReportedVideoWidth = 0
    private var lastReportedVideoHeight = 0

    private val pendingFrames = BoundedVideoFrameQueue(maxFrames = 8)
    private val availableInputIndices = ArrayDeque<Int>(8)
    private val codecOutputs = KotlinCodecOutputs()

    @Volatile
    var activeStillGuard: StillFrameGuard? = null
    private val firstFrameTracker = KotlinFirstFrameTracker()
    private val transitionActive = AtomicBoolean(false)
    private val released = AtomicBoolean(false)

    private val isStillOverlayVisible: Boolean
        get() = stillBitmapPool.visibleSeq != 0L

    // Triple-buffered reusable StillFrame bitmap pool protecting both displayed & in-flight pending bitmaps
    private val stillBitmapPool = StillBitmapPoolTracker<Bitmap>(capacity = 3)
    private val consecutiveNdkHiddenFrames = AtomicInteger(0)
    private val ndkStillEvictStartedAtMs = AtomicLong(0L)

    private val fpsWindowLock = Any()
    private val framesInWindow = AtomicInteger(0)
    private var lastFpsTimestampMs = System.currentTimeMillis()
    private val lastPreviewSavedMs = AtomicLong(0L)
    private val previewCopyInFlight = AtomicBoolean(false)
    private val previewScratchLock = Any()
    private var previewScratchBitmap: Bitmap? = null
    private var previewScratchWidth: Int = 0
    private var previewScratchHeight: Int = 0
    @Volatile
    private var lastPostedFrameWidth: Int = 0
    @Volatile
    private var lastPostedFrameHeight: Int = 0
    @Volatile
    private var currentFps = 0

    /**
     * Marks whether a host/display/rotation switch or first-frame transition currently requires
     * per-frame `onVideoFrameRendered` Main-thread callbacks on the Kotlin `MediaCodec` fallback path.
     */
    fun setTransitionActive(active: Boolean) {
        transitionActive.set(active)
    }

    /**
     * Drops unused StillFrame bitmap pool references (and all pooled bitmaps when the still overlay
     * is hidden) plus any idle preview scratch bitmap without calling `.recycle()` on HWUI-bound bitmaps.
     */
    fun trimStillMemory() {
        val visible = isStillOverlayVisible
        val evicted = stillBitmapPool.evictAllIfNotDisplayed(stillVisible = visible)
        if (!visible && evicted > 0) {
            mainHandler.post {
                if (!isStillOverlayVisible && stillOverlayView.visibility != View.VISIBLE) {
                    stillOverlayView.setImageDrawable(null)
                }
            }
        }
        if (!previewCopyInFlight.get()) {
            synchronized(previewScratchLock) {
                if (!previewCopyInFlight.get()) {
                    previewScratchBitmap = null
                    previewScratchWidth = 0
                    previewScratchHeight = 0
                }
            }
        }
    }

    fun onTrimMemory(level: Int) {
        if (level >= TRIM_MEMORY_PRESSURE_THRESHOLD) {
            trimStillMemory()
        }
    }

    private fun applySurfaceFrameRateIfChangedLocked(targetSurface: Surface?, hz: Float) {
        val quantized = quantizeSurfaceFrameRateHz(hz)
        if (targetSurface == null || !targetSurface.isValid) return
        if (appliedSurfaceFrameRateHz != quantized) {
            appliedSurfaceFrameRateHz = quantized
            applySurfaceFrameRate(targetSurface, quantized)
        }
    }

    private fun armLtpoIdleReleaseLocked() {
        decodeHandler.removeCallbacks(ltpoIdleReleaseRunnable)
        decodeHandler.postDelayed(ltpoIdleReleaseRunnable, LTPO_IDLE_RELEASE_MS)
    }

    fun setUltraLowLatencyMode(enabled: Boolean) {
        ultraLowLatencyMode = enabled
        playoutPacer.ultraLowLatencyMode = enabled
        pendingFrames.ultraLowLatencyMode = enabled
    }

    fun setTargetRefreshHz(refreshHz: Float) {
        val quantized = if (refreshHz <= 0f) 0f else quantizeSurfaceFrameRateHz(refreshHz.coerceIn(30f, 120f))
        if (quantized > 0f) {
            targetRefreshHz = quantized
        }
        if (released.get()) return
        decodeHandler.post {
            if (released.get()) return@post
            applySurfaceFrameRateIfChangedLocked(surface, quantized)
        }
    }

    fun releaseSurfaceFrameRateForIdle() {
        if (released.get()) return
        decodeHandler.post {
            if (released.get()) return@post
            decodeHandler.removeCallbacks(ltpoIdleReleaseRunnable)
            applySurfaceFrameRateIfChangedLocked(surface, 0f)
        }
    }

    internal fun setNegotiatedColorSpace(spec: VideoColorSpaceSpec) {
        negotiatedColorSpace = spec
    }

    fun setNegotiatedColorSpace(colorPrimaries: String?, colorTransfer: String?, colorMode: String = "auto") {
        negotiatedColorSpace = VideoColorSpaceSpec.fromProtocol(colorPrimaries, colorTransfer, colorMode)
    }

    fun attachSurface(newSurface: Surface, requestKeyframe: Boolean = true) {
        if (released.get()) return
        decodeHandler.post {
            if (released.get()) return@post
            val sameSurface = (surface === newSurface)
            surface = newSurface
            appliedSurfaceFrameRateHz = -1f
            applySurfaceFrameRateIfChangedLocked(newSurface, targetRefreshHz)
            if (!sameSurface) {
                if (codec != null) {
                    releaseCodecLocked()
                }
                continuityGate.reset()
                if (requestKeyframe) {
                    onRequestKeyframe()
                }
            } else if (codec == null) {
                continuityGate.reset()
                if (requestKeyframe) {
                    onRequestKeyframe()
                }
            }
        }
    }

    fun resetFirstFrameNotification(): Long {
        lastPostedFrameWidth = 0
        lastPostedFrameHeight = 0
        return firstFrameTracker.resetForNewSession()
    }

    private fun hideStillOverlayIfVisible(guard: StillFrameGuard) {
        val seq = stillBitmapPool.visibleSeq
        if (seq == 0L) return
        mainHandler.post {
            // Only the active connection may retire the exact still seen by this callback.
            if (activeStillGuard === guard && stillBitmapPool.tryHide(seq)) {
                stillOverlayView.visibility = View.GONE
            }
        }
    }

    fun detachSurface() {
        firstFrameTracker.resetForNewSession()
        lastPostedFrameWidth = 0
        lastPostedFrameHeight = 0
        val visible = isStillOverlayVisible
        val evicted = stillBitmapPool.evictAllIfNotDisplayed(stillVisible = visible)
        if (!visible && evicted > 0) {
            mainHandler.post {
                if (!isStillOverlayVisible && stillOverlayView.visibility != View.VISIBLE) {
                    stillOverlayView.setImageDrawable(null)
                }
            }
        }
        if (released.get()) return
        decodeSyncExecutor.runSync(SURFACE_DRAIN_TIMEOUT_MS) {
            releaseCodecLocked()
            surface = null
        }
    }

    /**
     * Registers a live Surface owned by the NDK Zero-GC decoder solely for `PixelCopy` preview
     * snapshots and refresh-rate hinting, without attaching Kotlin MediaCodec to it.
     * Synchronously drains any active Kotlin `MediaCodec` before returning so BufferQueue
     * ownership transitions cleanly.
     */
    fun bindExternalSurfaceForTelemetry(externalSurface: Surface?) {
        if (released.get()) return
        decodeSyncExecutor.runSync(SURFACE_DRAIN_TIMEOUT_MS) {
            if (released.get()) return@runSync
            releaseCodecLocked()
            surface = externalSurface
            appliedSurfaceFrameRateHz = -1f
            applySurfaceFrameRateIfChangedLocked(externalSurface, targetRefreshHz)
        }
    }

    private fun resolveAndRecordVideoSize(width: Int, height: Int): Pair<Int, Int> {
        var sizeChanged = false
        val effectiveW: Int
        val effectiveH: Int
        synchronized(videoSizeLock) {
            effectiveW = if (width > 0) width else lastReportedVideoWidth
            effectiveH = if (height > 0) height else lastReportedVideoHeight
            if (effectiveW > 0 && effectiveH > 0 &&
                (effectiveW != lastReportedVideoWidth || effectiveH != lastReportedVideoHeight)
            ) {
                lastReportedVideoWidth = effectiveW
                lastReportedVideoHeight = effectiveH
                sizeChanged = true
            }
        }
        if (sizeChanged) {
            mainHandler.post { onVideoSizeChanged(effectiveW, effectiveH) }
        }
        return effectiveW to effectiveH
    }

    /**
     * Unified hook for Wave 1 NDK Zero-GC decoder telemetry: updates [StillFrameGuard], hides the
     * 4:4:4 `BitmapOverlay` immediately when motion resumes, reports real `liveFps`, and drives
     * throttled `PixelCopy` preview thumbnails on the live `SurfaceView`.
     */
    fun onExternalVideoFrameMeta(
        guard: StillFrameGuard,
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        renderedFramesDelta: Int = 1
    ) {
        if (released.get() || activeStillGuard !== guard) return
        val (effectiveW, effectiveH) = resolveAndRecordVideoSize(width, height)
        guard.onVideoFrame(gopId, frameId, effectiveW, effectiveH)

        hideStillOverlayIfVisible(guard)

        if (renderedFramesDelta > 0) {
            recordDecodedFrames(renderedFramesDelta, effectiveW, effectiveH, guard)
            if (!isStillOverlayVisible && stillBitmapPool.pooledCount() > 0) {
                val nowMs = System.currentTimeMillis()
                ndkStillEvictStartedAtMs.compareAndSet(0L, nowMs)
                val frames = consecutiveNdkHiddenFrames.addAndGet(renderedFramesDelta)
                val startedAt = ndkStillEvictStartedAtMs.get()
                if (frames >= NDK_STILL_EVICT_FRAMES || (startedAt > 0L && nowMs - startedAt >= NDK_STILL_EVICT_MS)) {
                    consecutiveNdkHiddenFrames.set(0)
                    ndkStillEvictStartedAtMs.set(0L)
                    val evicted = stillBitmapPool.evictAllIfNotDisplayed(stillVisible = false)
                    if (evicted > 0) {
                        mainHandler.post {
                            if (!isStillOverlayVisible && stillOverlayView.visibility != View.VISIBLE) {
                                stillOverlayView.setImageDrawable(null)
                            }
                        }
                    }
                }
            } else {
                consecutiveNdkHiddenFrames.set(0)
                ndkStillEvictStartedAtMs.set(0L)
            }
        }
    }

    fun onExternalFpsReport(guard: StillFrameGuard, fps: Int, gopId: Int, frameId: Int, width: Int, height: Int) {
        if (released.get() || activeStillGuard !== guard) return
        val (effectiveW, effectiveH) = resolveAndRecordVideoSize(width, height)
        if (gopId > 0 || frameId > 0) {
            guard.onVideoFrame(gopId, frameId, effectiveW, effectiveH)
            if (fps > 0) {
                hideStillOverlayIfVisible(guard)
            }
        }
        val clampedFps = fps.coerceAtLeast(0)
        synchronized(fpsWindowLock) {
            currentFps = clampedFps
        }
        if (clampedFps == 0) {
            releaseSurfaceFrameRateForIdle()
        } else {
            val alignedHz = quantizeSurfaceFrameRateHz(minOf(targetRefreshHz, clampedFps.toFloat()))
            decodeHandler.post {
                if (!released.get()) {
                    applySurfaceFrameRateIfChangedLocked(surface, alignedHz)
                    armLtpoIdleReleaseLocked()
                }
            }
        }
        postVideoStats(guard, clampedFps, effectiveW, effectiveH)
        if (clampedFps > 0 && effectiveW > 0 && effectiveH > 0) {
            maybeRequestSurfacePreviewSnapshot(effectiveW, effectiveH, System.currentTimeMillis())
        }
    }

    fun submitVideoFrame(
        guard: StillFrameGuard,
        gopId: Int,
        frameId: Int,
        ptsUs: Long,
        width: Int,
        height: Int,
        codecId: Int,
        flags: Int,
        payload: ByteArray,
        keyframeReceivedNs: Long
    ) {
        if (released.get()) return
        val receivedAtNs = System.nanoTime()
        val submitEpoch = firstFrameTracker.currentEpoch
        decodeHandler.post {
            if (released.get() || !firstFrameTracker.isEpochCurrent(submitEpoch) || activeStillGuard !== guard) return@post
            val s = surface ?: return@post
            if (!s.isValid) return@post

            val isKeyframe = (flags and VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME) != 0
            val isDisposable = (flags and VideoCodecConfigKey.VIDEO_FLAG_DISPOSABLE) != 0
            val desiredKey = VideoCodecConfigKey.fromFrame(width, height, codecId, flags, negotiatedColorSpace)
            val keyframeHdrStaticInfo = if (isKeyframe) {
                Hdr10Cta861StaticMetadata.resolveForConfigKey(desiredKey, payload)
            } else {
                null
            }
            val hdrStaticMatches = !isKeyframe || configuredHdrStaticInfo.contentEquals(keyframeHdrStaticInfo)
            val canReuseActive = codec != null &&
                hdrStaticMatches &&
                configuredKey?.matchesActiveCodec(
                    desiredKey,
                    adaptiveMaxWidth = configuredAdaptiveMaxWidth,
                    adaptiveMaxHeight = configuredAdaptiveMaxHeight
                ) == true
            if (canReuseActive) {
                if (configuredKey != desiredKey) {
                    configuredKey = desiredKey
                }
            } else {
                if (!isKeyframe) {
                    if (!continuityGate.isWaitingForKeyframe) {
                        continuityGate.reset()
                        onRequestKeyframe()
                    }
                    return@post
                }
                if (!reconfigureCodecLocked(s, desiredKey, guard, keyframeHdrStaticInfo)) {
                    return@post
                }
            }

            if (isDisposable && !isKeyframe && pendingFrames.size >= pendingFrames.effectiveMaxFrames) {
                continuityGate.recordSkippedDisposable(gopId, frameId)
                return@post
            }

            when (continuityGate.evaluate(gopId, frameId, flags)) {
                VideoContinuityDecision.DROP_WAIT_KEYFRAME -> return@post
                VideoContinuityDecision.REQUEST_KEYFRAME -> {
                    pendingFrames.clear()
                    onRequestKeyframe()
                    return@post
                }
                VideoContinuityDecision.ACCEPT -> Unit
            }

            val enqueueResult = pendingFrames.enqueue(
                PendingVideoFrame(
                    ptsUs = ptsUs,
                    isKeyframe = isKeyframe,
                    payload = payload,
                    renderEpoch = submitEpoch,
                    keyframeReceivedNs = keyframeReceivedNs,
                    isDisposable = isDisposable,
                    receivedAtNs = receivedAtNs
                )
            )
            if (enqueueResult == EnqueueResult.DROPPED_DISPOSABLE) {
                return@post
            }
            if (enqueueResult == EnqueueResult.OVERFLOW_NEEDS_KEYFRAME) {
                continuityGate.reset()
                onRequestKeyframe()
                return@post
            }

            val activeKey = configuredKey ?: desiredKey
            guard.onVideoFrame(gopId, frameId, activeKey.width, activeKey.height)
            resolveAndRecordVideoSize(activeKey.width, activeKey.height)

            // Do NOT hide stillOverlayView on input enqueue: wait until MediaCodec actually
            // renders a decoded output frame in onOutputBufferAvailable() to avoid a black flash.
            drainInputQueueLocked()
        }
    }

    fun clearStillOverlay() {
        activeStillGuard?.onStillCleared()
        stillBitmapPool.clearAll()
        mainHandler.post {
            if (stillBitmapPool.visibleSeq != 0L) return@post
            if (stillOverlayView.visibility != View.GONE) {
                stillOverlayView.visibility = View.GONE
            }
            stillOverlayView.setImageDrawable(null)
        }
    }

    fun submitStillFrame(
        guard: StillFrameGuard,
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        payload: ByteArray
    ) {
        if (released.get()) return
        val receivedNs = System.nanoTime()
        val originTarget = previewTargetProvider?.invoke()
        val submitEpoch = firstFrameTracker.currentEpoch
        val genSnapshot = guard.snapshotIfAccepted(gopId, frameId, width, height) ?: return
        fun isCurrent(): Boolean =
            !released.get() && firstFrameTracker.isEpochCurrent(submitEpoch) &&
                guard.isGenerationCurrent(genSnapshot, activeStillGuard)

        try {
            stillExecutor.execute {
                if (!isCurrent()) return@execute
                val decoded = decodeStillWithPooledBitmap(payload, width, height) ?: return@execute
                val (pendingSeq, bmp) = decoded
                if (!isCurrent()) {
                    stillBitmapPool.clearPendingIf(pendingSeq, bmp)
                    return@execute
                }

                val scopedCallback = onScopedPreviewSnapshot
                val previewCallback = onPreviewSnapshot ?: onPreviewBitmapReady
                val nowMs = System.currentTimeMillis()
                val prevSavedMs = lastPreviewSavedMs.get()
                val scopeMatches = previewTargetProvider == null ||
                    PreviewSnapshotScopeGuard.matches(originTarget, previewTargetProvider.invoke())
                if (scopeMatches &&
                    (scopedCallback != null || previewCallback != null) &&
                    nowMs - prevSavedMs >= PREVIEW_SNAPSHOT_INTERVAL_MS &&
                    lastPreviewSavedMs.compareAndSet(prevSavedMs, nowMs)
                ) {
                    try {
                        if (scopedCallback != null && originTarget != null) {
                            scopedCallback.invoke(originTarget.hostId, originTarget.displayId, bmp)
                        } else {
                            previewCallback?.invoke(bmp)
                        }
                    } catch (_: Throwable) {
                    }
                }

                if (!isCurrent()) {
                    stillBitmapPool.clearPendingIf(pendingSeq, bmp)
                    return@execute
                }
                mainHandler.post {
                    if (!isCurrent()) {
                        stillBitmapPool.clearPendingIf(pendingSeq, bmp)
                        return@post
                    }
                    if (!stillBitmapPool.tryMarkDisplayed(pendingSeq, bmp)) {
                        return@post
                    }
                    stillOverlayView.setImageBitmap(bmp)
                    stillOverlayView.visibility = View.VISIBLE
                    onStatsUpdate(0, width, height, true)
                    if (firstFrameTracker.tryMarkRendered(submitEpoch, outputActuallyRendered = true)) {
                        onFirstFrameRendered?.invoke()
                    }
                    onVideoFrameRendered?.invoke(width, height, receivedNs)
                }
            }
        } catch (_: RejectedExecutionException) {
        }
    }

    /**
     * Decodes a still frame into an idle pool slot via `BitmapFactory.Options.inBitmap`,
     * excluding BOTH the currently displayed bitmap AND any in-flight `pending` bitmap,
     * and never synchronously recycling replaced bitmaps (safe for HWUI RenderThread).
     */
    private fun decodeStillWithPooledBitmap(payload: ByteArray, width: Int, height: Int): Pair<Long, Bitmap>? {
        val neededBytes = width.toLong() * height.toLong() * 4L
        val slot = stillBitmapPool.selectSlotForDecode { candidate ->
            !candidate.isRecycled &&
                candidate.isMutable &&
                candidate.config == Bitmap.Config.ARGB_8888 &&
                candidate.allocationByteCount.toLong() >= neededBytes
        }

        val reusable = slot.reusable
        val decoded: Bitmap? = if (reusable != null) {
            val opts = BitmapFactory.Options().apply {
                inMutable = true
                inSampleSize = 1
                inPreferredConfig = Bitmap.Config.ARGB_8888
                inBitmap = reusable
            }
            try {
                BitmapFactory.decodeByteArray(payload, 0, payload.size, opts)
            } catch (_: IllegalArgumentException) {
                val fallbackOpts = BitmapFactory.Options().apply {
                    inMutable = true
                    inPreferredConfig = Bitmap.Config.ARGB_8888
                }
                BitmapFactory.decodeByteArray(payload, 0, payload.size, fallbackOpts)
            }
        } else {
            val freshOpts = BitmapFactory.Options().apply {
                inMutable = true
                inPreferredConfig = Bitmap.Config.ARGB_8888
            }
            BitmapFactory.decodeByteArray(payload, 0, payload.size, freshOpts)
        }

        val bmp = decoded ?: return null
        val seq = stillBitmapPool.commitDecodedPending(slot.slotIndex, bmp)
        return seq to bmp
    }

    private fun drainInputQueueLocked() {
        val mc = codec ?: return
        while (availableInputIndices.isNotEmpty() && !pendingFrames.isEmpty()) {
            val inIdx = availableInputIndices.removeFirst()
            val frame = pendingFrames.pollFirst() ?: break
            try {
                val outcome = feedCodecInputBuffer(
                    frame = frame,
                    inputBuffer = mc.getInputBuffer(inIdx),
                    pendingFrames = pendingFrames,
                    continuityGate = continuityGate,
                    queuePayload = { size, isKeyframe ->
                        val mcFlags = if (isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                        mc.queueInputBuffer(inIdx, 0, size, codecOutputs.register(frame), mcFlags)
                    },
                    queueEmptyInput = { ptsUs ->
                        mc.queueInputBuffer(inIdx, 0, 0, ptsUs, 0)
                    },
                    onRequestKeyframe = onRequestKeyframe
                )
                if (outcome == InputBufferDrainOutcome.RESET_GOP_REQUEST_KEYFRAME) {
                    return
                }
            } catch (_: Throwable) {
                releaseCodecLocked()
                continuityGate.reset()
                onRequestKeyframe()
                return
            }
        }
    }

    private fun postVideoStats(guard: StillFrameGuard, fps: Int, width: Int, height: Int) {
        mainHandler.post {
            if (activeStillGuard === guard) onStatsUpdate(fps, width, height, stillBitmapPool.visibleSeq != 0L)
        }
    }

    private fun recordDecodedFrames(delta: Int, width: Int, height: Int, guard: StillFrameGuard) {
        val now = System.currentTimeMillis()
        var fpsToReport: Int? = null
        synchronized(fpsWindowLock) {
            val c = framesInWindow.addAndGet(delta)
            val elapsed = now - lastFpsTimestampMs
            if (elapsed >= 1000L) {
                val computed = ((c * 1000L) / elapsed).toInt()
                currentFps = computed
                framesInWindow.set(0)
                lastFpsTimestampMs = now
                fpsToReport = computed
            }
        }
        val fpsSnapshot = fpsToReport ?: return
        postVideoStats(guard, fpsSnapshot, width, height)
        maybeRequestSurfacePreviewSnapshot(width, height, now)
    }

    private fun maybeRequestSurfacePreviewSnapshot(videoWidth: Int, videoHeight: Int, nowMs: Long) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
        if (released.get()) return
        val scopedCallback = onScopedPreviewSnapshot
        val callback = onPreviewSnapshot ?: onPreviewBitmapReady
        if (scopedCallback == null && callback == null) return
        val sv = surfaceView ?: return
        val prevSavedMs = lastPreviewSavedMs.get()
        if (nowMs - prevSavedMs < PREVIEW_SNAPSHOT_INTERVAL_MS) return
        val originTarget = previewTargetProvider?.invoke()
        if (previewTargetProvider != null && originTarget == null) return
        if (!previewCopyInFlight.compareAndSet(false, true)) return

        val (outW, outH) = computePreviewSnapshotSize(videoWidth, videoHeight, PREVIEW_SNAPSHOT_MAX_WIDTH)
        if (outW <= 0 || outH <= 0) {
            previewCopyInFlight.set(false)
            return
        }

        val s = surface
        if (s == null || !s.isValid) {
            previewCopyInFlight.set(false)
            return
        }

        val targetBitmap: Bitmap = try {
            synchronized(previewScratchLock) {
                val existing = previewScratchBitmap
                if (existing != null &&
                    !existing.isRecycled &&
                    previewScratchWidth == outW &&
                    previewScratchHeight == outH
                ) {
                    existing
                } else {
                    val created = Bitmap.createBitmap(outW, outH, Bitmap.Config.ARGB_8888)
                    previewScratchBitmap = created
                    previewScratchWidth = outW
                    previewScratchHeight = outH
                    created
                }
            }
        } catch (_: Throwable) {
            previewCopyInFlight.set(false)
            return
        }

        try {
            PixelCopy.request(
                sv,
                targetBitmap,
                { copyResult ->
                    try {
                        val scopeMatches = previewTargetProvider == null ||
                            PreviewSnapshotScopeGuard.matches(originTarget, previewTargetProvider.invoke())
                        if (copyResult == PixelCopy.SUCCESS && !released.get() && scopeMatches) {
                            lastPreviewSavedMs.set(System.currentTimeMillis())
                            if (scopedCallback != null && originTarget != null) {
                                scopedCallback.invoke(originTarget.hostId, originTarget.displayId, targetBitmap)
                            } else {
                                callback?.invoke(targetBitmap)
                            }
                        }
                    } catch (_: Throwable) {
                    } finally {
                        previewCopyInFlight.set(false)
                        if (released.get()) {
                            synchronized(previewScratchLock) {
                                if (previewScratchBitmap === targetBitmap) {
                                    previewScratchBitmap = null
                                    previewScratchWidth = 0
                                    previewScratchHeight = 0
                                }
                            }
                        }
                    }
                },
                previewCopyHandler
            )
        } catch (_: Throwable) {
            previewCopyInFlight.set(false)
        }
    }

    private fun reconfigureCodecLocked(
        s: Surface,
        key: VideoCodecConfigKey,
        guard: StillFrameGuard,
        hdrStaticInfo: ByteArray? = null
    ): Boolean {
        releaseCodecLocked()
        val resolvedHdrStaticInfo = if (key.colorTransfer == VideoColorSpaceSpec.COLOR_TRANSFER_ST2084) {
            hdrStaticInfo ?: Hdr10Cta861StaticMetadata.DEFAULT_DISPLAY_P3_1000.encodeCta861Type1()
        } else {
            null
        }
        val mime = if (key.codecId == 2) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val sessionId = ++codecSessionId
        val targetFpsInt = targetRefreshHz.roundToInt().coerceIn(30, 120)
        val (adaptiveMaxW, adaptiveMaxH) = computeAdaptiveMaxDimensions(key.width, key.height)
        val buildFormat = { includeOperatingRate: Boolean, includeProfileHint: Boolean, includeVendorKeys: Boolean, includeAdaptiveMax: Boolean ->
            MediaFormat.createVideoFormat(mime, key.width, key.height).apply {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                } else {
                    setInteger("low-latency", 1)
                }
                setInteger(MediaFormat.KEY_FRAME_RATE, targetFpsInt)
                if (includeOperatingRate) {
                    setInteger(MediaFormat.KEY_OPERATING_RATE, maxOf(120, targetFpsInt))
                }
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                if (includeVendorKeys) {
                    // Vendor low-latency hints (Amlogic / Qualcomm / MediaTek / Dimensity)
                    setInteger("vendor.low-latency.enable", 1)
                    setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.mtk-ext-dec-low-latency.enable", 1)
                    setInteger("vdec-lowlatency", 1)
                    setInteger("vendor.sec-dec-output.delay", 0)
                }
                if (includeAdaptiveMax) {
                    setInteger(MediaFormat.KEY_MAX_WIDTH, adaptiveMaxW)
                    setInteger(MediaFormat.KEY_MAX_HEIGHT, adaptiveMaxH)
                }
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(adaptiveMaxW * adaptiveMaxH, 2 * 1024 * 1024))
                if (includeProfileHint && key.codecId == 2) {
                    when {
                        key.isChroma444 && key.isTenBit -> setInteger(MediaFormat.KEY_PROFILE, 0x20000)
                        key.isChroma444 -> setInteger(MediaFormat.KEY_PROFILE, 0x10000)
                        key.isTenBit -> setInteger(
                            MediaFormat.KEY_PROFILE,
                            MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10
                        )
                    }
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    val isHdr = key.colorTransfer == VideoColorSpaceSpec.COLOR_TRANSFER_ST2084 ||
                        key.colorTransfer == VideoColorSpaceSpec.COLOR_TRANSFER_HLG
                    val explicitRange = when (key.colorRange) {
                        VideoColorSpaceSpec.COLOR_RANGE_FULL -> MediaFormat.COLOR_RANGE_FULL
                        VideoColorSpaceSpec.COLOR_RANGE_LIMITED -> MediaFormat.COLOR_RANGE_LIMITED
                        else -> if (isHdr) MediaFormat.COLOR_RANGE_LIMITED else null
                    }
                    if (explicitRange != null) {
                        setInteger(MediaFormat.KEY_COLOR_RANGE, explicitRange)
                    }
                    setInteger(MediaFormat.KEY_COLOR_STANDARD, key.colorStandard)
                    setInteger(MediaFormat.KEY_COLOR_TRANSFER, key.colorTransfer)
                    Hdr10Cta861StaticMetadata.applyToFormatIfPq(
                        colorTransfer = key.colorTransfer,
                        hdrStaticInfo = resolvedHdrStaticInfo
                    ) { formatKey, buffer ->
                        setByteBuffer(formatKey, buffer)
                    }
                }
            }
        }
        var configMode = "full"
        var usedAdaptiveMax = false
        var lastReconfigErr: Throwable? = null
        val startedCodec = configureAndStartCodecWithCleanup(
            create = {
                try {
                    MediaCodec.createDecoderByType(mime).also { mc ->
                        mc.setCallback(
                            object : MediaCodec.Callback() {
                                override fun onInputBufferAvailable(activeCodec: MediaCodec, index: Int) {
                                    if (sessionId != codecSessionId || codec !== activeCodec || released.get()) return
                                    availableInputIndices.addLast(index)
                                    drainInputQueueLocked()
                                }

                                override fun onOutputBufferAvailable(
                                    activeCodec: MediaCodec,
                                    index: Int,
                                    info: MediaCodec.BufferInfo
                                ) {
                                    if (sessionId != codecSessionId || codec !== activeCodec || released.get()) return
                                    try {
                                        val hasPicture = info.size > 0 &&
                                            (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0
                                        val inFlightBeforeTake = codecOutputs.inFlightCount
                                        val meta = if (hasPicture) codecOutputs.takeForRendering(
                                            info.presentationTimeUs,
                                            firstFrameTracker.currentEpoch
                                        ) else null
                                        if (meta == null) {
                                            activeCodec.releaseOutputBuffer(index, false)
                                            return
                                        }
                                        val nowNs = System.nanoTime()
                                        val decodedBacklog = inFlightBeforeTake + pendingFrames.size
                                        val frameAgeMs = if (meta.receivedAtNs > 0L) {
                                            ((nowNs - meta.receivedAtNs).coerceAtLeast(0L) / 1_000_000L).toInt()
                                        } else {
                                            0
                                        }
                                        if (shouldDropDecodedOutputForCatchup(
                                                pacer = playoutPacer,
                                                firstFrameAlreadyRendered = firstFrameTracker.hasRendered(meta.renderEpoch),
                                                backlogFrames = decodedBacklog,
                                                frameAgeMs = frameAgeMs
                                            )
                                        ) {
                                            activeCodec.releaseOutputBuffer(index, false)
                                            return
                                        }
                                        val fallbackFps = targetRefreshHz.roundToInt().coerceIn(30, 120)
                                        val arrivalNs = if (meta.receivedAtNs > 0L) meta.receivedAtNs else nowNs
                                        val renderTsNs = playoutPacer.computeRenderTimestampNs(
                                            nowNs = nowNs,
                                            ptsUs = info.presentationTimeUs,
                                            fallbackFps = fallbackFps,
                                            arrivalNs = arrivalNs
                                        )
                                        if (renderTsNs != null) {
                                            activeCodec.releaseOutputBuffer(index, renderTsNs)
                                        } else {
                                            activeCodec.releaseOutputBuffer(index, true)
                                        }
                                        val activeCadenceHz = quantizeSurfaceFrameRateHz(
                                            minOf(targetRefreshHz, playoutPacer.estimatedCadenceFps().toFloat())
                                        )
                                        applySurfaceFrameRateIfChangedLocked(surface, activeCadenceHz)
                                        armLtpoIdleReleaseLocked()
                                        val renderedEpoch = meta.renderEpoch
                                        if (!firstFrameTracker.isEpochCurrent(renderedEpoch)) return
                                        val cfg = configuredKey
                                        val w = cfg?.width ?: 0
                                        val h = cfg?.height ?: 0
                                        hideStillOverlayIfVisible(guard)
                                        val isFirstFrame = firstFrameTracker.tryMarkRendered(
                                            renderedEpoch,
                                            outputActuallyRendered = true
                                        )
                                        if (isFirstFrame) {
                                            onFirstFrameRendered?.let { cb ->
                                                mainHandler.post {
                                                    if (!released.get() && firstFrameTracker.isEpochCurrent(renderedEpoch)) {
                                                        cb()
                                                    }
                                                }
                                            }
                                        }
                                        val sizeChanged = w > 0 && h > 0 &&
                                            (w != lastPostedFrameWidth || h != lastPostedFrameHeight)
                                        if (w > 0 && h > 0) {
                                            lastPostedFrameWidth = w
                                            lastPostedFrameHeight = h
                                        }
                                        if (shouldPostKotlinFrameRenderedToMain(
                                                isFirstFrame = isFirstFrame,
                                                sizeChanged = sizeChanged,
                                                transitionActive = transitionActive.get()
                                            )
                                        ) {
                                            onVideoFrameRendered?.let { cb ->
                                                mainHandler.post {
                                                    if (!released.get() && firstFrameTracker.isEpochCurrent(renderedEpoch)) {
                                                        cb(w, h, meta.gopStartNs)
                                                    }
                                                }
                                            }
                                        }
                                        recordDecodedFrames(1, w, h, guard)
                                    } catch (t: Throwable) {
                                        VelaDiagnosticLog.e(
                                            "MediaCodec",
                                            "outputBuffer error session=$sessionId err=${t.javaClass.simpleName}: ${t.message}"
                                        )
                                        releaseCodecLocked()
                                        continuityGate.reset()
                                        onRequestKeyframe()
                                    }
                                }

                                override fun onError(activeCodec: MediaCodec, e: MediaCodec.CodecException) {
                                    if (sessionId != codecSessionId || codec !== activeCodec || released.get()) return
                                    VelaDiagnosticLog.e(
                                        "MediaCodec",
                                        "onError session=$sessionId code=${e.errorCode} recoverable=${e.isRecoverable} transient=${e.isTransient} msg=${e.diagnosticInfo}"
                                    )
                                    releaseCodecLocked()
                                    continuityGate.reset()
                                    onRequestKeyframe()
                                }

                                override fun onOutputFormatChanged(activeCodec: MediaCodec, format: MediaFormat) {
                                    // Dimensions are authoritatively tracked from VideoFrameHeader.
                                }
                            },
                            decodeHandler
                        )
                    }
                } catch (t: Throwable) {
                    lastReconfigErr = t
                    throw t
                }
            },
            attemptCount = 4,
            configureAttempt = { mc, attempt ->
                val format = when (attempt) {
                    0 -> {
                        configMode = "full"
                        usedAdaptiveMax = true
                        buildFormat(true, key.isTenBit || key.isChroma444, true, true)
                    }
                    1 -> {
                        configMode = "no-profile-hint"
                        usedAdaptiveMax = true
                        buildFormat(true, false, true, true)
                    }
                    2 -> {
                        configMode = "minimal"
                        usedAdaptiveMax = true
                        buildFormat(false, false, true, true)
                    }
                    else -> {
                        configMode = "bare"
                        usedAdaptiveMax = false
                        buildFormat(false, false, false, false)
                    }
                }
                try {
                    mc.configure(format, s, null, 0)
                    true
                } catch (t: Throwable) {
                    lastReconfigErr = t
                    if (attempt == 0) {
                        VelaDiagnosticLog.w(
                            "MediaCodec",
                            "configure primary failed mime=$mime ${key.width}x${key.height} retrying without profile hint: ${t.javaClass.simpleName}: ${t.message}"
                        )
                    } else if (attempt == 1) {
                        VelaDiagnosticLog.w(
                            "MediaCodec",
                            "configure no-profile failed mime=$mime ${key.width}x${key.height} retrying minimal format: ${t.javaClass.simpleName}: ${t.message}"
                        )
                    } else if (attempt == 2) {
                        VelaDiagnosticLog.w(
                            "MediaCodec",
                            "configure minimal failed mime=$mime ${key.width}x${key.height} retrying bare format without vendor keys: ${t.javaClass.simpleName}: ${t.message}"
                        )
                    }
                    throw t
                }
            },
            start = { mc ->
                try {
                    mc.start()
                } catch (t: Throwable) {
                    lastReconfigErr = t
                    throw t
                }
            },
            release = { mc ->
                try {
                    mc.stop()
                } catch (_: Throwable) {
                }
                try {
                    mc.release()
                } catch (_: Throwable) {
                }
            }
        )
        if (startedCodec == null) {
            val err = lastReconfigErr
            VelaDiagnosticLog.e(
                "MediaCodec",
                "reconfigure failed session=$sessionId mime=$mime ${key.width}x${key.height} err=${err?.javaClass?.simpleName}: ${err?.message}"
            )
            releaseCodecLocked()
            return false
        }
        codec = startedCodec
        configuredKey = key
        configuredHdrStaticInfo = resolvedHdrStaticInfo
        configuredAdaptiveMaxWidth = if (usedAdaptiveMax) adaptiveMaxW else 0
        configuredAdaptiveMaxHeight = if (usedAdaptiveMax) adaptiveMaxH else 0
        VelaDiagnosticLog.i(
            "MediaCodec",
            "configured session=$sessionId mime=$mime ${key.width}x${key.height} mode=$configMode adaptiveMax=${configuredAdaptiveMaxWidth}x${configuredAdaptiveMaxHeight} tenBit=${key.isTenBit} chroma444=${key.isChroma444} std=${key.colorStandard} xfer=${key.colorTransfer}"
        )
        return true
    }

    private fun releaseCodecLocked() {
        decodeHandler.removeCallbacks(ltpoIdleReleaseRunnable)
        codecSessionId += 1L
        pendingFrames.clear()
        availableInputIndices.clear()
        continuityGate.reset()
        playoutPacer.reset()
        codecOutputs.clear()
        try {
            codec?.stop()
        } catch (_: Throwable) {
        }
        try {
            codec?.release()
        } catch (_: Throwable) {
        }
        codec = null
        configuredKey = null
        configuredHdrStaticInfo = null
        configuredAdaptiveMaxWidth = 0
        configuredAdaptiveMaxHeight = 0
        appliedSurfaceFrameRateHz = -1f
        lastPostedFrameWidth = 0
        lastPostedFrameHeight = 0
        activeStillGuard?.onCodecReleased()
    }

    fun release() {
        if (!released.compareAndSet(false, true)) return
        stillExecutor.shutdownNow()
        synchronized(previewScratchLock) {
            previewScratchBitmap = null
            previewScratchWidth = 0
            previewScratchHeight = 0
        }
        mainHandler.post {
            stillOverlayView.setImageDrawable(null)
            // Drop pool references without synchronous recycle() so HWUI never draws a recycled bitmap.
            stillBitmapPool.clearAll()
        }
        decodeHandler.post {
            releaseCodecLocked()
            surface = null
        }
        decodeThread.quitSafely()
        previewCopyThread.quitSafely()
    }
}
