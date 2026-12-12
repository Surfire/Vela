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
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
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
    val colorStandard: Int = VideoColorSpaceSpec.COLOR_STANDARD_BT709,
    val colorTransfer: Int = VideoColorSpaceSpec.COLOR_TRANSFER_SDR_VIDEO
) {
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
                colorStandard = colorSpace.colorStandard,
                colorTransfer = colorSpace.colorTransfer
            )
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
        pending = null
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
        pending = null
        nextCursor = 0
        for (i in slots.indices) {
            slots[i] = null
        }
    }
}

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

    @Synchronized
    fun isGenerationCurrent(expectedGeneration: Long): Boolean = expectedGeneration == videoGeneration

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
    val gopId: Int = 0,
    val frameId: Int = 0,
    val renderEpoch: Long = 0L
)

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
    fun tryMarkRendered(candidateEpoch: Long, outputActuallyRendered: Boolean): Boolean {
        if (!outputActuallyRendered || candidateEpoch != epoch) return false
        if (firstFrameNotifiedForEpoch) return false
        firstFrameNotifiedForEpoch = true
        return true
    }
}

internal enum class EnqueueResult {
    ENQUEUED,
    OVERFLOW_NEEDS_KEYFRAME
}

/**
 * Bounded input queue for asynchronous MediaCodec feeding with strict IPPP reference safety.
 */
internal class BoundedVideoFrameQueue(private val maxFrames: Int = 8) {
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
        if (deque.size >= maxFrames) {
            deque.clear()
            return EnqueueResult.OVERFLOW_NEEDS_KEYFRAME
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
 * Pure JVM-testable gate deciding whether an incoming `StillFrame` PNG should cover `SurfaceView`:
 * - Kotlin MediaCodec path (`!ndkActive`): allowed (`onVideoFrame` updates `StillFrameGuard`
 *   synchronously per frame).
 * - NDK Zero-GC path (`ndkActive`): ONLY allowed when the remote host is locked (Windows Winlogon
 *   GDI lock-screen fallback). Normal unlocked desktop streaming renders directly on the HWC
 *   `SurfaceView` without 250ms-polled `ImageView` overlays that cause stale-frame and layer flicker.
 */
internal fun shouldAcceptStillOverlay(ndkActive: Boolean, isRemoteLocked: Boolean): Boolean =
    !ndkActive || isRemoteLocked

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

    @Synchronized
    fun onSurfaceAvailable(surface: S, tryAttachNdk: Boolean, attachNdk: (S) -> Boolean): Boolean {
        if (tryAttachNdk && ndkActive && activeSurface === surface) {
            return true
        }
        activeSurface = surface
        if (tryAttachNdk && attachNdk(surface)) {
            ndkActive = true
            return true
        }
        ndkActive = false
        return false
    }

    @Synchronized
    fun onSurfaceDestroyed(): Boolean {
        activeSurface = null
        val wasNdk = ndkActive
        ndkActive = false
        return wasNdk
    }

    @Synchronized
    fun onDisconnected(): Boolean {
        val wasNdk = ndkActive
        ndkActive = false
        return wasNdk
    }

    @Synchronized
    fun onKotlinVideoFrame(isSurfaceValid: (S) -> Boolean): VideoFallbackAction<S> {
        if (!ndkActive) {
            return VideoFallbackAction(shouldDetachNdk = false, surfaceToReattachToKotlin = null)
        }
        ndkActive = false
        val surf = activeSurface?.takeIf(isSurfaceValid)
        return VideoFallbackAction(shouldDetachNdk = true, surfaceToReattachToKotlin = surf)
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
 * API 29-safe helper applying refresh rate hint to a Surface:
 * - API 31+ (Android 12+): uses `CHANGE_FRAME_RATE_ALWAYS` for crisp 60/120Hz switches.
 * - API 30 (Android 11): uses 2-arg `Surface.setFrameRate`.
 * - API 29 (Android 10): no-op (window `preferredDisplayModeId` / `preferredRefreshRate` handles it).
 */
internal fun applySurfaceFrameRate(surface: Surface?, refreshHz: Float) {
    if (surface == null || !surface.isValid) return
    val clamped = refreshHz.coerceIn(60f, 120f)
    try {
        when {
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
                surface.setFrameRate(
                    clamped,
                    Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                    Surface.CHANGE_FRAME_RATE_ALWAYS
                )
            }
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.R -> {
                surface.setFrameRate(
                    clamped,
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
class FrameSurfacePresenter(
    private val stillOverlayView: ImageView,
    private val onStatsUpdate: (fps: Int, width: Int, height: Int, stillActive: Boolean) -> Unit,
    private val onRequestKeyframe: () -> Unit,
    private val onVideoSizeChanged: (width: Int, height: Int) -> Unit = { _, _ -> },
    private val onPreviewBitmapReady: ((Bitmap) -> Unit)? = null,
    private val surfaceView: SurfaceView? = null,
    private val onPreviewSnapshot: ((Bitmap) -> Unit)? = onPreviewBitmapReady,
    initialTargetRefreshHz: Float = 60f,
    private val onFirstFrameRendered: (() -> Unit)? = null,
    private val onVideoFrameRendered: ((width: Int, height: Int, gopId: Int, frameId: Int, isKeyframe: Boolean) -> Unit)? = null
) {
    private data class InFlightFrameMeta(
        val ptsUs: Long,
        val gopId: Int,
        val frameId: Int,
        val isKeyframe: Boolean,
        val renderEpoch: Long
    )

    companion object {
        private const val PREVIEW_SNAPSHOT_INTERVAL_MS = 15_000L
        private const val PREVIEW_SNAPSHOT_MAX_WIDTH = 480
        private const val MAX_IN_FLIGHT_META = 32
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private val decodeThread = HandlerThread("vela-decode").apply { start() }
    private val decodeHandler = Handler(decodeThread.looper)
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
    private var targetRefreshHz: Float = initialTargetRefreshHz.coerceIn(60f, 120f)
    @Volatile
    private var negotiatedColorSpace: VideoColorSpaceSpec = VideoColorSpaceSpec()
    private var codec: MediaCodec? = null
    private var codecSessionId: Long = 0L
    private var configuredKey: VideoCodecConfigKey? = null
    private var waitingForKeyframe = true
    private var hasAcceptedFrame = false
    private var lastAcceptedGopId = 0
    private var lastAcceptedFrameId = 0
    private var lastReportedVideoWidth = 0
    private var lastReportedVideoHeight = 0

    private val pendingFrames = BoundedVideoFrameQueue(maxFrames = 8)
    private val availableInputIndices = ArrayDeque<Int>(8)
    private val inFlightFrames = ArrayDeque<InFlightFrameMeta>(16)

    private val stillGuard = StillFrameGuard()
    private val firstFrameTracker = KotlinFirstFrameTracker()
    private val currentVideoGeneration = AtomicLong(0L)
    private val stillOverlayVisible = AtomicBoolean(false)
    private val released = AtomicBoolean(false)

    // Triple-buffered reusable StillFrame bitmap pool protecting both displayed & in-flight pending bitmaps
    private val stillBitmapPool = StillBitmapPoolTracker<Bitmap>(capacity = 3)

    private val framesInWindow = AtomicInteger(0)
    private var lastFpsTimestampMs = System.currentTimeMillis()
    private val lastPreviewSavedMs = AtomicLong(0L)
    private val previewCopyInFlight = AtomicBoolean(false)
    @Volatile
    private var currentFps = 0

    fun setTargetRefreshHz(refreshHz: Float) {
        val clamped = refreshHz.coerceIn(60f, 120f)
        targetRefreshHz = clamped
        if (released.get()) return
        decodeHandler.post {
            if (released.get()) return@post
            applySurfaceFrameRate(surface, clamped)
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
            applySurfaceFrameRate(newSurface, targetRefreshHz)
            if (!sameSurface) {
                if (codec != null) {
                    releaseCodecLocked()
                }
                waitingForKeyframe = true
                if (requestKeyframe) {
                    onRequestKeyframe()
                }
            } else if (codec == null) {
                waitingForKeyframe = true
                if (requestKeyframe) {
                    onRequestKeyframe()
                }
            }
        }
    }

    fun resetFirstFrameNotification(): Long = firstFrameTracker.resetForNewSession()

    private fun advanceVideoGeneration(gen: Long) {
        currentVideoGeneration.accumulateAndGet(gen) { cur, next -> if (next > cur) next else cur }
    }

    private fun hideStillOverlayIfVisible() {
        if (stillOverlayVisible.compareAndSet(true, false)) {
            mainHandler.post {
                if (stillOverlayView.visibility == View.VISIBLE) {
                    stillOverlayView.visibility = View.GONE
                }
            }
        }
    }

    private fun consumeInFlightMetaLocked(ptsUs: Long): InFlightFrameMeta? {
        if (inFlightFrames.isEmpty()) return null
        val exactIdx = inFlightFrames.indexOfFirst { it.ptsUs == ptsUs }
        if (exactIdx >= 0) {
            val found = inFlightFrames[exactIdx]
            repeat(exactIdx + 1) { inFlightFrames.removeFirst() }
            return found
        }
        return inFlightFrames.removeFirst()
    }

    fun detachSurface() {
        firstFrameTracker.resetForNewSession()
        if (released.get()) return
        decodeHandler.post {
            releaseCodecLocked()
            surface = null
        }
    }

    /**
     * Registers a live Surface owned by the NDK Zero-GC decoder solely for `PixelCopy` preview
     * snapshots and refresh-rate hinting, without attaching Kotlin MediaCodec to it.
     */
    fun bindExternalSurfaceForTelemetry(externalSurface: Surface?) {
        if (released.get()) return
        decodeHandler.post {
            if (released.get()) return@post
            releaseCodecLocked()
            surface = externalSurface
            applySurfaceFrameRate(externalSurface, targetRefreshHz)
        }
    }

    /**
     * Unified hook for Wave 1 NDK Zero-GC decoder telemetry: updates [StillFrameGuard], hides the
     * 4:4:4 `BitmapOverlay` immediately when motion resumes, reports real `liveFps`, and drives
     * throttled `PixelCopy` preview thumbnails on the live `SurfaceView`.
     */
    fun onExternalVideoFrameMeta(
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        renderedFramesDelta: Int = 1
    ) {
        if (released.get()) return
        val effectiveW = if (width > 0) width else lastReportedVideoWidth
        val effectiveH = if (height > 0) height else lastReportedVideoHeight
        val gen = stillGuard.onVideoFrame(gopId, frameId, effectiveW, effectiveH)
        advanceVideoGeneration(gen)

        if (effectiveW > 0 && effectiveH > 0 &&
            (effectiveW != lastReportedVideoWidth || effectiveH != lastReportedVideoHeight)
        ) {
            lastReportedVideoWidth = effectiveW
            lastReportedVideoHeight = effectiveH
            mainHandler.post { onVideoSizeChanged(effectiveW, effectiveH) }
        }

        hideStillOverlayIfVisible()

        if (renderedFramesDelta > 0) {
            recordDecodedFrames(renderedFramesDelta, effectiveW, effectiveH, stillActive = false)
        }
    }

    fun onExternalFpsReport(fps: Int, gopId: Int, frameId: Int, width: Int, height: Int) {
        if (released.get()) return
        val effectiveW = if (width > 0) width else lastReportedVideoWidth
        val effectiveH = if (height > 0) height else lastReportedVideoHeight
        if (gopId > 0 || frameId > 0) {
            val gen = stillGuard.onVideoFrame(gopId, frameId, effectiveW, effectiveH)
            advanceVideoGeneration(gen)
            if (fps > 0) {
                hideStillOverlayIfVisible()
            }
        }
        if (effectiveW > 0 && effectiveH > 0 &&
            (effectiveW != lastReportedVideoWidth || effectiveH != lastReportedVideoHeight)
        ) {
            lastReportedVideoWidth = effectiveW
            lastReportedVideoHeight = effectiveH
            mainHandler.post { onVideoSizeChanged(effectiveW, effectiveH) }
        }
        currentFps = fps.coerceAtLeast(0)
        val stillNow = stillOverlayVisible.get()
        mainHandler.post { onStatsUpdate(currentFps, effectiveW, effectiveH, stillNow) }
        if (fps > 0 && effectiveW > 0 && effectiveH > 0) {
            maybeRequestSurfacePreviewSnapshot(effectiveW, effectiveH, System.currentTimeMillis())
        }
    }

    fun submitVideoFrame(
        gopId: Int,
        frameId: Int,
        ptsUs: Long,
        width: Int,
        height: Int,
        codecId: Int,
        flags: Int,
        payload: ByteArray
    ) {
        if (released.get()) return
        val submitEpoch = firstFrameTracker.currentEpoch
        decodeHandler.post {
            if (released.get() || !firstFrameTracker.isEpochCurrent(submitEpoch)) return@post
            val s = surface ?: return@post
            if (!s.isValid) return@post

            val isKeyframe = (flags and VideoCodecConfigKey.VIDEO_FLAG_KEYFRAME) != 0
            val desiredKey = VideoCodecConfigKey.fromFrame(width, height, codecId, flags, negotiatedColorSpace)
            if (codec == null || configuredKey != desiredKey) {
                if (!isKeyframe) {
                    if (!waitingForKeyframe) {
                        waitingForKeyframe = true
                        onRequestKeyframe()
                    }
                    return@post
                }
                if (!reconfigureCodecLocked(s, desiredKey)) {
                    return@post
                }
                waitingForKeyframe = false
            }

            if (waitingForKeyframe && !isKeyframe) return@post

            // IPPP continuity guard: tolerate small forward gaps (1..4) caused by skipped
            // disposable non-reference frames, while requesting a clean IDR on GOP changes,
            // out-of-order frames, or larger unhealed gaps.
            if (!isKeyframe && hasAcceptedFrame) {
                val frameGap = frameId.toUInt() - lastAcceptedFrameId.toUInt()
                if (gopId != lastAcceptedGopId || frameGap == 0u || frameGap > 4u) {
                    pendingFrames.clear()
                    waitingForKeyframe = true
                    hasAcceptedFrame = false
                    onRequestKeyframe()
                    return@post
                }
            }
            waitingForKeyframe = false

            val enqueueResult = pendingFrames.enqueue(
                PendingVideoFrame(
                    ptsUs = ptsUs,
                    isKeyframe = isKeyframe,
                    payload = payload,
                    gopId = gopId,
                    frameId = frameId,
                    renderEpoch = submitEpoch
                )
            )
            if (enqueueResult == EnqueueResult.OVERFLOW_NEEDS_KEYFRAME) {
                waitingForKeyframe = true
                hasAcceptedFrame = false
                onRequestKeyframe()
                return@post
            }

            hasAcceptedFrame = true
            lastAcceptedGopId = gopId
            lastAcceptedFrameId = frameId

            val activeKey = configuredKey ?: desiredKey
            val gen = stillGuard.onVideoFrame(gopId, frameId, activeKey.width, activeKey.height)
            advanceVideoGeneration(gen)

            if (activeKey.width > 0 && activeKey.height > 0 &&
                (activeKey.width != lastReportedVideoWidth || activeKey.height != lastReportedVideoHeight)
            ) {
                lastReportedVideoWidth = activeKey.width
                lastReportedVideoHeight = activeKey.height
                val reportedW = activeKey.width
                val reportedH = activeKey.height
                mainHandler.post { onVideoSizeChanged(reportedW, reportedH) }
            }

            // Do NOT hide stillOverlayView on input enqueue: wait until MediaCodec actually
            // renders a decoded output frame in onOutputBufferAvailable() to avoid a black flash.
            drainInputQueueLocked()
        }
    }

    fun clearStillOverlay() {
        val gen = stillGuard.onStillCleared()
        advanceVideoGeneration(gen)
        stillOverlayVisible.set(false)
        stillBitmapPool.clearAll()
        mainHandler.post {
            if (stillOverlayView.visibility != View.GONE) {
                stillOverlayView.visibility = View.GONE
            }
            stillOverlayView.setImageDrawable(null)
        }
    }

    fun submitStillFrame(
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        payload: ByteArray
    ) {
        if (released.get()) return
        val submitEpoch = firstFrameTracker.currentEpoch
        try {
            stillExecutor.execute {
                if (released.get() || !firstFrameTracker.isEpochCurrent(submitEpoch)) return@execute
                val genSnapshot = stillGuard.snapshotIfAccepted(gopId, frameId, width, height) ?: return@execute
                if (!stillGuard.isGenerationCurrent(genSnapshot) || currentVideoGeneration.get() != genSnapshot) {
                    return@execute
                }

                val decoded = decodeStillWithPooledBitmap(payload, width, height) ?: return@execute
                val (pendingSeq, bmp) = decoded
                if (!stillGuard.isGenerationCurrent(genSnapshot) ||
                    currentVideoGeneration.get() != genSnapshot ||
                    !firstFrameTracker.isEpochCurrent(submitEpoch) ||
                    released.get()
                ) {
                    stillBitmapPool.clearPendingIf(pendingSeq, bmp)
                    return@execute
                }

                val previewCallback = onPreviewSnapshot ?: onPreviewBitmapReady
                val nowMs = System.currentTimeMillis()
                val prevSavedMs = lastPreviewSavedMs.get()
                if (previewCallback != null &&
                    nowMs - prevSavedMs >= PREVIEW_SNAPSHOT_INTERVAL_MS &&
                    lastPreviewSavedMs.compareAndSet(prevSavedMs, nowMs)
                ) {
                    try {
                        previewCallback.invoke(bmp)
                    } catch (_: Throwable) {
                    }
                }

                if (!stillGuard.isGenerationCurrent(genSnapshot) ||
                    currentVideoGeneration.get() != genSnapshot ||
                    !firstFrameTracker.isEpochCurrent(submitEpoch) ||
                    released.get()
                ) {
                    stillBitmapPool.clearPendingIf(pendingSeq, bmp)
                    return@execute
                }
                mainHandler.post {
                    if (!stillGuard.isGenerationCurrent(genSnapshot) ||
                        currentVideoGeneration.get() != genSnapshot ||
                        !firstFrameTracker.isEpochCurrent(submitEpoch) ||
                        released.get()
                    ) {
                        stillBitmapPool.clearPendingIf(pendingSeq, bmp)
                        return@post
                    }
                    if (!stillBitmapPool.tryMarkDisplayed(pendingSeq, bmp)) {
                        return@post
                    }
                    stillOverlayVisible.set(true)
                    stillOverlayView.setImageBitmap(bmp)
                    stillOverlayView.visibility = View.VISIBLE
                    onStatsUpdate(0, width, height, true)
                    if (firstFrameTracker.tryMarkRendered(submitEpoch, outputActuallyRendered = true)) {
                        onFirstFrameRendered?.invoke()
                    }
                    onVideoFrameRendered?.invoke(width, height, gopId, frameId, true)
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
                val buf = mc.getInputBuffer(inIdx)
                if (buf != null && buf.capacity() >= frame.payload.size) {
                    buf.clear()
                    buf.put(frame.payload)
                    val mcFlags = if (frame.isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                    mc.queueInputBuffer(inIdx, 0, frame.payload.size, frame.ptsUs, mcFlags)
                    if (inFlightFrames.size >= MAX_IN_FLIGHT_META) {
                        inFlightFrames.removeFirst()
                    }
                    inFlightFrames.addLast(
                        InFlightFrameMeta(
                            ptsUs = frame.ptsUs,
                            gopId = frame.gopId,
                            frameId = frame.frameId,
                            isKeyframe = frame.isKeyframe,
                            renderEpoch = frame.renderEpoch
                        )
                    )
                } else {
                    mc.queueInputBuffer(inIdx, 0, 0, frame.ptsUs, 0)
                }
            } catch (_: Throwable) {
                releaseCodecLocked()
                waitingForKeyframe = true
                onRequestKeyframe()
                return
            }
        }
    }

    private fun recordDecodedFrames(delta: Int, width: Int, height: Int, stillActive: Boolean) {
        val c = framesInWindow.addAndGet(delta)
        val now = System.currentTimeMillis()
        val elapsed = now - lastFpsTimestampMs
        if (elapsed >= 1000L) {
            currentFps = ((c * 1000L) / elapsed).toInt()
            framesInWindow.set(0)
            lastFpsTimestampMs = now
            val fpsSnapshot = currentFps
            mainHandler.post { onStatsUpdate(fpsSnapshot, width, height, stillActive) }
            maybeRequestSurfacePreviewSnapshot(width, height, now)
        }
    }

    private fun maybeRequestSurfacePreviewSnapshot(videoWidth: Int, videoHeight: Int, nowMs: Long) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
        if (released.get()) return
        val callback = onPreviewSnapshot ?: onPreviewBitmapReady ?: return
        val sv = surfaceView ?: return
        val prevSavedMs = lastPreviewSavedMs.get()
        if (nowMs - prevSavedMs < PREVIEW_SNAPSHOT_INTERVAL_MS) return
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

        var bitmap: Bitmap? = null
        try {
            bitmap = Bitmap.createBitmap(outW, outH, Bitmap.Config.ARGB_8888)
            val targetBitmap = bitmap
            PixelCopy.request(
                sv,
                targetBitmap,
                { copyResult ->
                    try {
                        if (copyResult == PixelCopy.SUCCESS && !released.get()) {
                            lastPreviewSavedMs.set(System.currentTimeMillis())
                            callback.invoke(targetBitmap)
                        }
                    } catch (_: Throwable) {
                    } finally {
                        previewCopyInFlight.set(false)
                        if (!targetBitmap.isRecycled) {
                            targetBitmap.recycle()
                        }
                    }
                },
                previewCopyHandler
            )
        } catch (_: Throwable) {
            previewCopyInFlight.set(false)
            try {
                if (bitmap != null && !bitmap.isRecycled) {
                    bitmap.recycle()
                }
            } catch (_: Throwable) {
            }
        }
    }

    private fun reconfigureCodecLocked(s: Surface, key: VideoCodecConfigKey): Boolean {
        releaseCodecLocked()
        val mime = if (key.codecId == 2) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val sessionId = ++codecSessionId
        return try {
            val mc = MediaCodec.createDecoderByType(mime)
            val targetFpsInt = targetRefreshHz.roundToInt().coerceIn(60, 120)
            val buildFormat = { includeOperatingRate: Boolean, includeProfileHint: Boolean ->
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
                    // Vendor low-latency hints (Qualcomm / MediaTek / Dimensity)
                    setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(key.width * key.height, 2 * 1024 * 1024))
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
                        val colorSpec = negotiatedColorSpace
                        val explicitRange = when (colorSpec.colorRange) {
                            VideoColorSpaceSpec.COLOR_RANGE_FULL -> MediaFormat.COLOR_RANGE_FULL
                            VideoColorSpaceSpec.COLOR_RANGE_LIMITED -> MediaFormat.COLOR_RANGE_LIMITED
                            else -> if (colorSpec.isHdr) MediaFormat.COLOR_RANGE_LIMITED else null
                        }
                        if (explicitRange != null) {
                            setInteger(MediaFormat.KEY_COLOR_RANGE, explicitRange)
                        }
                        setInteger(MediaFormat.KEY_COLOR_STANDARD, key.colorStandard)
                        setInteger(MediaFormat.KEY_COLOR_TRANSFER, key.colorTransfer)
                    }
                }
            }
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
                            val shouldRender = info.size > 0 &&
                                (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0
                            activeCodec.releaseOutputBuffer(index, shouldRender)
                            if (shouldRender) {
                                val meta = consumeInFlightMetaLocked(info.presentationTimeUs)
                                val cfg = configuredKey
                                val w = cfg?.width ?: 0
                                val h = cfg?.height ?: 0
                                hideStillOverlayIfVisible()
                                val renderedEpoch = meta?.renderEpoch ?: firstFrameTracker.currentEpoch
                                if (firstFrameTracker.isEpochCurrent(renderedEpoch)) {
                                    if (firstFrameTracker.tryMarkRendered(renderedEpoch, outputActuallyRendered = true)) {
                                        onFirstFrameRendered?.let { cb ->
                                            mainHandler.post {
                                                if (!released.get() && firstFrameTracker.isEpochCurrent(renderedEpoch)) {
                                                    cb()
                                                }
                                            }
                                        }
                                    }
                                    onVideoFrameRendered?.let { cb ->
                                        val gop = meta?.gopId ?: -1
                                        val fid = meta?.frameId ?: -1
                                        val kf = meta?.isKeyframe ?: false
                                        mainHandler.post {
                                            if (!released.get() && firstFrameTracker.isEpochCurrent(renderedEpoch)) {
                                                cb(w, h, gop, fid, kf)
                                            }
                                        }
                                    }
                                }
                                recordDecodedFrames(1, w, h, false)
                            }
                        } catch (t: Throwable) {
                            VelaDiagnosticLog.e(
                                "MediaCodec",
                                "outputBuffer error session=$sessionId err=${t.javaClass.simpleName}: ${t.message}"
                            )
                            releaseCodecLocked()
                            waitingForKeyframe = true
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
                        waitingForKeyframe = true
                        onRequestKeyframe()
                    }

                    override fun onOutputFormatChanged(activeCodec: MediaCodec, format: MediaFormat) {
                        // Dimensions are authoritatively tracked from VideoFrameHeader.
                    }
                },
                decodeHandler
            )
            var configMode = "full"
            val configured = try {
                mc.configure(buildFormat(true, key.isTenBit || key.isChroma444), s, null, 0)
                true
            } catch (firstErr: Throwable) {
                VelaDiagnosticLog.w(
                    "MediaCodec",
                    "configure primary failed mime=$mime ${key.width}x${key.height} retrying without profile hint: ${firstErr.javaClass.simpleName}: ${firstErr.message}"
                )
                try {
                    configMode = "no-profile-hint"
                    mc.configure(buildFormat(true, false), s, null, 0)
                    true
                } catch (secondErr: Throwable) {
                    VelaDiagnosticLog.w(
                        "MediaCodec",
                        "configure no-profile failed mime=$mime ${key.width}x${key.height} retrying minimal format: ${secondErr.javaClass.simpleName}: ${secondErr.message}"
                    )
                    configMode = "minimal"
                    mc.configure(buildFormat(false, false), s, null, 0)
                    true
                }
            }
            if (!configured) {
                releaseCodecLocked()
                return false
            }
            mc.start()
            codec = mc
            configuredKey = key
            VelaDiagnosticLog.i(
                "MediaCodec",
                "configured session=$sessionId mime=$mime ${key.width}x${key.height} mode=$configMode tenBit=${key.isTenBit} chroma444=${key.isChroma444} std=${key.colorStandard} xfer=${key.colorTransfer}"
            )
            true
        } catch (t: Throwable) {
            VelaDiagnosticLog.e(
                "MediaCodec",
                "reconfigure failed session=$sessionId mime=$mime ${key.width}x${key.height} err=${t.javaClass.simpleName}: ${t.message}"
            )
            releaseCodecLocked()
            false
        }
    }

    private fun releaseCodecLocked() {
        codecSessionId += 1L
        pendingFrames.clear()
        availableInputIndices.clear()
        inFlightFrames.clear()
        hasAcceptedFrame = false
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
        advanceVideoGeneration(stillGuard.onCodecReleased())
    }

    fun release() {
        if (!released.compareAndSet(false, true)) return
        stillExecutor.shutdownNow()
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
