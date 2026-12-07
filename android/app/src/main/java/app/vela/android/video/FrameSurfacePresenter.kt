package app.vela.android.video

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.view.Surface
import android.view.View
import android.widget.ImageView
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/**
 * Pure Kotlin state tracker guarding the 250ms crisp still overlay against stale frames:
 * rejects still frames whose dimensions mismatch active video, whose gopId is behind
 * the latest video GOP, whose frameId is older than the latest motion frame in the same GOP,
 * or whose generation has been superseded by a newer video frame.
 */
internal class StillFrameGuard {
    var hasVideoFrame: Boolean = false
        private set
    var latestVideoGopId: Int = 0
        private set
    var latestVideoFrameId: Int = 0
        private set
    var activeWidth: Int = 0
        private set
    var activeHeight: Int = 0
        private set
    var videoGeneration: Long = 0L
        private set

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

    fun onCodecReleased(): Long {
        activeWidth = 0
        activeHeight = 0
        videoGeneration += 1L
        return videoGeneration
    }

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
}

/**
 * Unified 2-layer zero-copy presenter (MIT Axiomatic Convergence):
 * 1) VideoStream: Hardware MediaCodec directly bound to SurfaceView (zero GPU copy, low-latency vendor flags, Display P3).
 * 2) BitmapOverlay: Crisp 4:4:4 lossless still frame overlay after 250ms idle (also reused by M3 RFB backend).
 */
class FrameSurfacePresenter(
    private val stillOverlayView: ImageView,
    private val onStatsUpdate: (fps: Int, width: Int, height: Int, stillActive: Boolean) -> Unit,
    private val onRequestKeyframe: () -> Unit,
    private val onVideoSizeChanged: (width: Int, height: Int) -> Unit = { _, _ -> },
    private val onPreviewBitmapReady: ((Bitmap) -> Unit)? = null
) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val decodeThread = HandlerThread("vela-decode").apply { start() }
    private val decodeHandler = Handler(decodeThread.looper)

    @Volatile
    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    private var configuredWidth = 0
    private var configuredHeight = 0
    private var configuredCodecId = 0
    private var waitingForKeyframe = true
    private var lastReportedVideoWidth = 0
    private var lastReportedVideoHeight = 0

    private val stillGuard = StillFrameGuard()
    private val currentVideoGeneration = AtomicLong(0L)

    private val framesInWindow = AtomicInteger(0)
    private var lastFpsTimestampMs = System.currentTimeMillis()
    private var lastPreviewSavedMs = 0L
    @Volatile
    private var currentFps = 0

    fun attachSurface(newSurface: Surface) {
        decodeHandler.post {
            val sameSurface = (surface === newSurface)
            surface = newSurface
            try {
                newSurface.setFrameRate(60f, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
            } catch (_: Throwable) {
            }
            if (!sameSurface) {
                if (codec != null) {
                    releaseCodecLocked()
                }
                waitingForKeyframe = true
                onRequestKeyframe()
            } else if (codec == null) {
                waitingForKeyframe = true
                onRequestKeyframe()
            }
        }
    }

    fun detachSurface() {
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
        decodeHandler.post {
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
            waitingForKeyframe = false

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
            mainHandler.post {
                if (stillOverlayView.visibility == View.VISIBLE) {
                    stillOverlayView.visibility = View.GONE
                }
            }

            val mc = codec ?: return@post
            try {
                val inIdx = mc.dequeueInputBuffer(8_000L)
                if (inIdx >= 0) {
                    val buf = mc.getInputBuffer(inIdx)
                    if (buf != null && buf.capacity() >= payload.size) {
                        buf.clear()
                        buf.put(payload)
                        val mcFlags = if (isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                        mc.queueInputBuffer(inIdx, 0, payload.size, ptsUs, mcFlags)
                    } else {
                        mc.queueInputBuffer(inIdx, 0, 0, ptsUs, 0)
                    }
                }

                val info = MediaCodec.BufferInfo()
                while (true) {
                    val outIdx = mc.dequeueOutputBuffer(info, 0L)
                    if (outIdx >= 0) {
                        mc.releaseOutputBuffer(outIdx, true)
                        recordDecodedFrame(width, height, false)
                    } else {
                        break
                    }
                }
            } catch (_: Throwable) {
                releaseCodecLocked()
                waitingForKeyframe = true
                onRequestKeyframe()
            }
        }
    }

    fun submitStillFrame(
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        payload: ByteArray
    ) {
        decodeHandler.post {
            val genSnapshot = stillGuard.videoGeneration
            if (!stillGuard.shouldAcceptStillFrame(gopId, frameId, width, height, genSnapshot)) {
                return@post
            }
            val bmp: Bitmap = BitmapFactory.decodeByteArray(payload, 0, payload.size) ?: return@post
            if (currentVideoGeneration.get() != genSnapshot) return@post
            val nowMs = System.currentTimeMillis()
            if (onPreviewBitmapReady != null && nowMs - lastPreviewSavedMs >= 15_000L) {
                lastPreviewSavedMs = nowMs
                try {
                    onPreviewBitmapReady.invoke(bmp)
                } catch (_: Throwable) {
                }
            }
            mainHandler.post {
                if (currentVideoGeneration.get() != genSnapshot) return@post
                stillOverlayView.setImageBitmap(bmp)
                stillOverlayView.visibility = View.VISIBLE
                onStatsUpdate(currentFps, width, height, true)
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
        }
    }

    private fun reconfigureCodecLocked(s: Surface, width: Int, height: Int, codecId: Int): Boolean {
        releaseCodecLocked()
        val mime = if (codecId == 2) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        return try {
            val mc = MediaCodec.createDecoderByType(mime)
            val fmt = MediaFormat.createVideoFormat(mime, width, height).apply {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                // Vendor low-latency hints (Qualcomm / MediaTek / Dimensity)
                setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(width * height, 2 * 1024 * 1024))
            }
            mc.configure(fmt, s, null, 0)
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
        currentVideoGeneration.set(stillGuard.onCodecReleased())
    }

    fun release() {
        decodeHandler.post {
            releaseCodecLocked()
            surface = null
        }
        decodeThread.quitSafely()
    }
}
