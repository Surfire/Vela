package app.vela.android.video

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaCodec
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
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.roundToInt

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
    val payload: ByteArray
)

internal enum class EnqueueResult {
    ENQUEUED,
    OVERFLOW_NEEDS_KEYFRAME
}

/**
 * Bounded input queue for asynchronous MediaCodec feeding with strict IPPP reference safety:
 * - Incoming keyframes always supersede any queued backlog from obsolete GOPs cleanly.
 * - Never silently drops a middle reference P-frame (which would corrupt the IPPP reference
 *   chain until the next IDR); if backlog genuinely exceeds [maxFrames], clears the broken
 *   delta queue and signals [EnqueueResult.OVERFLOW_NEEDS_KEYFRAME] so the caller requests an IDR.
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
            // A fresh IDR supersedes any queued frames waiting for decode.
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
 * Pure JVM-testable, thread-safe state machine coordinating Surface ownership between
 * the NDK Zero-GC AMediaCodec path and the Kotlin [FrameSurfacePresenter] fallback path.
 * Ensures an NDK→Kotlin fallback atomically clears NDK ownership and re-attaches the live
 * Surface to [FrameSurfacePresenter] before decoding the fallback frame (no black screen).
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
 * Unified 2-layer zero-copy presenter (MIT Axiomatic Convergence):
 * 1) VideoStream: Asynchronous MediaCodec.Callback directly bound to SurfaceView
 *    (zero GPU copy, immediate releaseOutputBuffer on decode completion so single-frame
 *    clicks are never trapped in the decoder, low-latency vendor flags, unified BT.709 Full Range).
 * 2) BitmapOverlay: Crisp 4:4:4 lossless still frame overlay decoded off the video thread
 *    on a dedicated low-priority single-thread executor so still decode & preview thumbnail
 *    disk I/O never stall 60fps video.
 */
class FrameSurfacePresenter(
    private val stillOverlayView: ImageView,
    private val onStatsUpdate: (fps: Int, width: Int, height: Int, stillActive: Boolean) -> Unit,
    private val onRequestKeyframe: () -> Unit,
    private val onVideoSizeChanged: (width: Int, height: Int) -> Unit = { _, _ -> },
    private val onPreviewBitmapReady: ((Bitmap) -> Unit)? = null,
    private val surfaceView: SurfaceView? = null,
    private val onPreviewSnapshot: ((Bitmap) -> Unit)? = onPreviewBitmapReady,
    initialTargetRefreshHz: Float = 60f
) {
    companion object {
        private const val PREVIEW_SNAPSHOT_INTERVAL_MS = 15_000L
        private const val PREVIEW_SNAPSHOT_MAX_WIDTH = 480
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
    private var codec: MediaCodec? = null
    private var codecSessionId: Long = 0L
    private var configuredWidth = 0
    private var configuredHeight = 0
    private var configuredCodecId = 0
    private var waitingForKeyframe = true
    private var hasAcceptedFrame = false
    private var lastAcceptedGopId = 0
    private var lastAcceptedFrameId = 0
    private var lastReportedVideoWidth = 0
    private var lastReportedVideoHeight = 0

    private val pendingFrames = BoundedVideoFrameQueue(maxFrames = 8)
    private val availableInputIndices = ArrayDeque<Int>(8)

    private val stillGuard = StillFrameGuard()
    private val currentVideoGeneration = AtomicLong(0L)
    private val stillOverlayVisible = AtomicBoolean(false)
    private val released = AtomicBoolean(false)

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
            val s = surface
            if (s != null && s.isValid) {
                try {
                    s.setFrameRate(clamped, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
                } catch (_: Throwable) {
                }
            }
        }
    }

    fun attachSurface(newSurface: Surface, requestKeyframe: Boolean = true) {
        if (released.get()) return
        decodeHandler.post {
            if (released.get()) return@post
            val sameSurface = (surface === newSurface)
            surface = newSurface
            try {
                newSurface.setFrameRate(targetRefreshHz, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
            } catch (_: Throwable) {
            }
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

    fun detachSurface() {
        if (released.get()) return
        decodeHandler.post {
            releaseCodecLocked()
            surface = null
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
        decodeHandler.post {
            if (released.get()) return@post
            val s = surface ?: return@post
            if (!s.isValid) return@post

            val isKeyframe = (flags and 0x01) != 0
            if (codec == null || width != configuredWidth || height != configuredHeight || codecId != configuredCodecId) {
                if (!isKeyframe) {
                    if (!waitingForKeyframe) {
                        waitingForKeyframe = true
                        onRequestKeyframe()
                    }
                    return@post
                }
                if (!reconfigureCodecLocked(s, width, height, codecId)) {
                    return@post
                }
                waitingForKeyframe = false
            }

            if (waitingForKeyframe && !isKeyframe) return@post

            // Strict IPPP continuity guard: never feed a delta frame across an unhealed gap or
            // mismatched GOP into the hardware decoder — request a clean IDR instead.
            if (!isKeyframe && hasAcceptedFrame) {
                val expectedFrameId = lastAcceptedFrameId + 1
                if (gopId != lastAcceptedGopId || frameId != expectedFrameId) {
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
                    payload = payload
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

            val gen = stillGuard.onVideoFrame(gopId, frameId, configuredWidth, configuredHeight)
            currentVideoGeneration.set(gen)

            if (configuredWidth > 0 && configuredHeight > 0 &&
                (configuredWidth != lastReportedVideoWidth || configuredHeight != lastReportedVideoHeight)
            ) {
                lastReportedVideoWidth = configuredWidth
                lastReportedVideoHeight = configuredHeight
                val reportedW = configuredWidth
                val reportedH = configuredHeight
                mainHandler.post { onVideoSizeChanged(reportedW, reportedH) }
            }

            // Hide still overlay immediately when motion video resumes.
            if (stillOverlayVisible.compareAndSet(true, false)) {
                mainHandler.post {
                    if (stillOverlayView.visibility == View.VISIBLE) {
                        stillOverlayView.visibility = View.GONE
                    }
                }
            }

            drainInputQueueLocked()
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
        try {
            stillExecutor.execute {
                if (released.get()) return@execute
                val genSnapshot = stillGuard.snapshotIfAccepted(gopId, frameId, width, height) ?: return@execute
                if (currentVideoGeneration.get() != genSnapshot) return@execute

                val bmp: Bitmap = BitmapFactory.decodeByteArray(payload, 0, payload.size) ?: return@execute
                if (currentVideoGeneration.get() != genSnapshot || released.get()) return@execute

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

                if (currentVideoGeneration.get() != genSnapshot || released.get()) return@execute
                mainHandler.post {
                    if (currentVideoGeneration.get() != genSnapshot || released.get()) return@post
                    stillOverlayVisible.set(true)
                    stillOverlayView.setImageBitmap(bmp)
                    stillOverlayView.visibility = View.VISIBLE
                    onStatsUpdate(0, width, height, true)
                }
            }
        } catch (_: RejectedExecutionException) {
        }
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

    private fun recordDecodedFrame(width: Int, height: Int, stillActive: Boolean) {
        val c = framesInWindow.incrementAndGet()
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

    /**
     * Throttled (~15s) PixelCopy snapshot of the live SurfaceView so Home card thumbnails
     * stay fresh even when the host disables periodic still-frame overlays.
     */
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

    private fun reconfigureCodecLocked(s: Surface, width: Int, height: Int, codecId: Int): Boolean {
        releaseCodecLocked()
        val mime = if (codecId == 2) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val sessionId = ++codecSessionId
        return try {
            val mc = MediaCodec.createDecoderByType(mime)
            val targetFpsInt = targetRefreshHz.roundToInt().coerceIn(60, 120)
            val buildFormat = { includeOperatingRate: Boolean ->
                MediaFormat.createVideoFormat(mime, width, height).apply {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    setInteger(MediaFormat.KEY_FRAME_RATE, targetFpsInt)
                    if (includeOperatingRate) {
                        // Use a realistic >=120fps operating rate instead of Short.MAX_VALUE:
                        // Qualcomm OMX rejects 32767 and falls back to power-saving clock (-1).
                        setInteger(MediaFormat.KEY_OPERATING_RATE, maxOf(120, targetFpsInt))
                    }
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    // Vendor low-latency hints (Qualcomm / MediaTek / Dimensity)
                    setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(width * height, 2 * 1024 * 1024))
                    // Unified BT.709 Full Range SDR color metadata matching macOS VideoToolbox encoder
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                        setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_FULL)
                        setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
                        setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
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
                            activeCodec.releaseOutputBuffer(index, true)
                            recordDecodedFrame(configuredWidth, configuredHeight, false)
                        } catch (_: Throwable) {
                            releaseCodecLocked()
                            waitingForKeyframe = true
                            onRequestKeyframe()
                        }
                    }

                    override fun onError(activeCodec: MediaCodec, e: MediaCodec.CodecException) {
                        if (sessionId != codecSessionId || codec !== activeCodec || released.get()) return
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
            try {
                mc.configure(buildFormat(true), s, null, 0)
            } catch (_: Throwable) {
                mc.configure(buildFormat(false), s, null, 0)
            }
            mc.start()
            codec = mc
            configuredWidth = width
            configuredHeight = height
            configuredCodecId = codecId
            true
        } catch (_: Throwable) {
            releaseCodecLocked()
            false
        }
    }

    private fun releaseCodecLocked() {
        codecSessionId += 1L
        pendingFrames.clear()
        availableInputIndices.clear()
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
        configuredWidth = 0
        configuredHeight = 0
        configuredCodecId = 0
        currentVideoGeneration.set(stillGuard.onCodecReleased())
    }

    fun release() {
        if (!released.compareAndSet(false, true)) return
        stillExecutor.shutdownNow()
        decodeHandler.post {
            releaseCodecLocked()
            surface = null
        }
        decodeThread.quitSafely()
        previewCopyThread.quitSafely()
    }
}
