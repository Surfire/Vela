package app.vela.android.video

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.os.SystemClock
import android.view.View
import kotlin.math.hypot

/**
 * Lightweight 120Hz local hardware cursor overlay layered cleanly above SurfaceView.
 * - Zero touch interception (`isClickable = false`, `isFocusable = false`).
 * - 32-entry LRU cache of decoded host cursor Bitmaps keyed by `shapeHash`.
 * - Draws a crisp fallback macOS-style vector arrow before the first shape image arrives.
 * - Supports 0ms local cursor prediction during trackpad/mouse/stylus motion, smoothly
 *   reconciled with authoritative host `onCursorUpdate` reports.
 */
class RemoteCursorOverlayView(context: Context) : View(context) {
    companion object {
        private const val MAX_CACHED_SHAPES = 32
        private const val LOCAL_PREDICTION_HOLD_MS = 45L
        private const val LOCAL_HIDE_GRACE_MS = 100L
        private const val RECONCILE_SNAP_THRESHOLD = 0.12f
        private const val RECONCILE_BLEND_ALPHA = 0.35f
        private const val TARGET_CURSOR_DP = 20f
        private const val MIN_CURSOR_SCALE = 0.45f
        private const val MAX_CURSOR_SCALE = 1.45f

        /**
         * Compute a density-normalized scale so 32px, 48px, and 64px HiDPI host cursor bitmaps
         * render at a clean ~20dp physical pointer size across phones (3x-3.5x) and tablets (2x).
         */
        fun computeCursorDrawScale(bitmapWidth: Int, bitmapHeight: Int, density: Float): Float {
            val maxDim = maxOf(bitmapWidth, bitmapHeight).coerceAtLeast(1).toFloat()
            val safeDensity = if (density.isFinite()) density.coerceIn(1f, 4f) else 1f
            val targetPx = TARGET_CURSOR_DP * safeDensity
            return (targetPx / maxDim).coerceIn(MIN_CURSOR_SCALE, MAX_CURSOR_SCALE)
        }
    }

    private data class CachedCursorShape(
        val bitmap: Bitmap,
        val hotX: Int,
        val hotY: Int,
        val width: Int,
        val height: Int
    )

    private val shapeCache = object : LinkedHashMap<Long, CachedCursorShape>(
        MAX_CACHED_SHAPES + 2,
        0.75f,
        true
    ) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<Long, CachedCursorShape>?): Boolean {
            return size > MAX_CACHED_SHAPES
        }
    }

    private val bitmapPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val arrowFillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.BLACK
        style = Paint.Style.FILL
    }
    private val arrowStrokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.WHITE
        style = Paint.Style.STROKE
        strokeWidth = 1.25f * context.resources.displayMetrics.density
        strokeJoin = Paint.Join.ROUND
        strokeCap = Paint.Cap.ROUND
    }
    private val arrowPath = Path()
    private val dstRect = RectF()
    private val density = context.resources.displayMetrics.density

    private var overlayEnabled = true
    private var cursorVisible = false
    private var cursorXNorm = 0.5f
    private var cursorYNorm = 0.5f
    private var activeShapeHash = 0L
    private var lastLocalPredictionMs = 0L

    init {
        isClickable = false
        isFocusable = false
        isFocusableInTouchMode = false
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        setWillNotDraw(false)
        rebuildArrowPath()
    }

    fun setCursorEnabled(enabled: Boolean) {
        if (overlayEnabled == enabled) return
        overlayEnabled = enabled
        visibility = if (enabled) VISIBLE else GONE
        if (enabled) {
            postInvalidateOnAnimation()
        }
    }

    /**
     * Immediate zero-latency local prediction for trackpad relative deltas (normalized space).
     */
    fun applyLocalDelta(dxNorm: Float, dyNorm: Float) {
        if (!overlayEnabled) return
        if (!dxNorm.isFinite() || !dyNorm.isFinite()) return
        cursorXNorm = (cursorXNorm + dxNorm).coerceIn(0f, 1f)
        cursorYNorm = (cursorYNorm + dyNorm).coerceIn(0f, 1f)
        cursorVisible = true
        lastLocalPredictionMs = SystemClock.uptimeMillis()
        postInvalidateOnAnimation()
    }

    /**
     * Immediate zero-latency local prediction for absolute pointer / mouse / stylus position.
     */
    fun applyLocalPosition(xNorm: Float, yNorm: Float) {
        if (!overlayEnabled) return
        if (!xNorm.isFinite() || !yNorm.isFinite()) return
        cursorXNorm = xNorm.coerceIn(0f, 1f)
        cursorYNorm = yNorm.coerceIn(0f, 1f)
        cursorVisible = true
        lastLocalPredictionMs = SystemClock.uptimeMillis()
        postInvalidateOnAnimation()
    }

    /**
     * Authoritative host cursor state update (called on Main thread after background PNG decode).
     */
    fun updateFromHost(
        visible: Boolean,
        hotX: Int,
        hotY: Int,
        width: Int,
        height: Int,
        xNorm: Float,
        yNorm: Float,
        shapeHash: Long,
        decodedBitmap: Bitmap?
    ) {
        if (decodedBitmap != null && shapeHash != 0L) {
            shapeCache[shapeHash] = CachedCursorShape(
                bitmap = decodedBitmap,
                hotX = hotX.coerceAtLeast(0),
                hotY = hotY.coerceAtLeast(0),
                width = width.coerceAtLeast(1),
                height = height.coerceAtLeast(1)
            )
        }
        if (shapeHash != 0L) {
            activeShapeHash = shapeHash
        }

        val nowMs = SystemClock.uptimeMillis()
        val elapsedLocalMs = nowMs - lastLocalPredictionMs
        val clampedX = if (xNorm.isFinite()) xNorm.coerceIn(0f, 1f) else cursorXNorm
        val clampedY = if (yNorm.isFinite()) yNorm.coerceIn(0f, 1f) else cursorYNorm

        if (!visible) {
            if (elapsedLocalMs >= LOCAL_HIDE_GRACE_MS) {
                cursorVisible = false
            }
        } else {
            cursorVisible = true
            val dist = hypot((clampedX - cursorXNorm).toDouble(), (clampedY - cursorYNorm).toDouble()).toFloat()
            if (elapsedLocalMs >= LOCAL_PREDICTION_HOLD_MS || dist >= RECONCILE_SNAP_THRESHOLD) {
                cursorXNorm = clampedX
                cursorYNorm = clampedY
            } else {
                cursorXNorm += (clampedX - cursorXNorm) * RECONCILE_BLEND_ALPHA
                cursorYNorm += (clampedY - cursorYNorm) * RECONCILE_BLEND_ALPHA
            }
        }

        if (overlayEnabled) {
            postInvalidateOnAnimation()
        }
    }

    fun clearShapes() {
        shapeCache.clear()
        activeShapeHash = 0L
        cursorVisible = false
        postInvalidateOnAnimation()
    }

    override fun onDraw(canvas: Canvas) {
        if (!overlayEnabled || !cursorVisible) return
        val w = width
        val h = height
        if (w <= 0 || h <= 0) return

        val px = cursorXNorm * w.toFloat()
        val py = cursorYNorm * h.toFloat()

        val cached = if (activeShapeHash != 0L) shapeCache[activeShapeHash] else null
        if (cached != null && !cached.bitmap.isRecycled) {
            val scale = computeCursorDrawScale(cached.width, cached.height, density)
            val drawW = cached.width * scale
            val drawH = cached.height * scale
            val left = px - cached.hotX * scale
            val top = py - cached.hotY * scale
            dstRect.set(left, top, left + drawW, top + drawH)
            canvas.drawBitmap(cached.bitmap, null, dstRect, bitmapPaint)
        } else {
            canvas.save()
            canvas.translate(px, py)
            canvas.drawPath(arrowPath, arrowFillPaint)
            canvas.drawPath(arrowPath, arrowStrokePaint)
            canvas.restore()
        }
    }

    private fun rebuildArrowPath() {
        val s = density
        arrowPath.reset()
        arrowPath.moveTo(0f, 0f)
        arrowPath.lineTo(0f, 13.5f * s)
        arrowPath.lineTo(3.6f * s, 10.6f * s)
        arrowPath.lineTo(6.1f * s, 16.0f * s)
        arrowPath.lineTo(8.3f * s, 15.0f * s)
        arrowPath.lineTo(5.8f * s, 9.7f * s)
        arrowPath.lineTo(10.3f * s, 9.7f * s)
        arrowPath.close()
    }
}
