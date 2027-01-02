package app.vela.android.session

import android.content.res.Configuration
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import app.vela.android.prefs.TargetDisplaySpec
import app.vela.android.prefs.VelaDisplayProfile
import kotlin.math.abs
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Disposition returned by [OrientationLayoutReconciler.onContainerLayout] to prevent stale
 * pre-layout passes (e.g. dismissing a bottom sheet right after `onConfigurationChanged`)
 * from overwriting `SessionUiState.isPortrait` backward during an active rotation transition.
 */
enum class ContainerLayoutDisposition {
    SETTLED,
    STALE_PRE_LAYOUT
}

/**
 * Debounce tier chosen by [OrientationLayoutReconciler.shouldTriggerGeometrySync]:
 * - [NONE]: No meaningful geometry or orientation change.
 * - [ORIENTATION_FLIP]: Portrait <-> Landscape boundary crossed; use snappy debounce so host
 *   virtual display flips immediately without sluggish lag.
 * - [GEOMETRY_RESIZE]: Same-orientation split-screen/foldable resize; use standard debounce.
 */
enum class GeometrySyncTrigger {
    NONE,
    ORIENTATION_FLIP,
    GEOMETRY_RESIZE
}

/**
 * Live hardware HEVC decoder dimension ceiling probed once from `MediaCodecList` /
 * `MediaCodecInfo.VideoCapabilities`.
 *
 * A ceiling of `0` means unconstrained (e.g. JVM unit test or no hardware HEVC VideoCapabilities).
 */
data class HardwareVideoSizeLimits(
    val maxWidth: Int = 0,
    val maxHeight: Int = 0
) {
    val hasExplicitBounds: Boolean
        get() = maxWidth > 0 && maxHeight > 0
}

/**
 * Pure JVM-testable orientation & container geometry math shared across `onCreate`,
 * `onConfigurationChanged`, `OnLayoutChangeListener`, `Hello`/`HelloAck`, and `SetOrientation`.
 */
object SessionOrientationGeometry {
    /**
     * Resolves whether an Android `Configuration` is portrait, prioritizing explicit
     * `screenWidthDp`/`screenHeightDp`, then `configOrientation`, then fallback pixel size.
     */
    fun resolveConfigPortrait(
        screenWidthDp: Int,
        screenHeightDp: Int,
        configOrientation: Int,
        fallbackWidthPx: Int = 0,
        fallbackHeightPx: Int = 0
    ): Boolean = when {
        screenWidthDp > 0 && screenHeightDp > 0 -> screenHeightDp >= screenWidthDp
        configOrientation == Configuration.ORIENTATION_PORTRAIT -> true
        configOrientation == Configuration.ORIENTATION_LANDSCAPE -> false
        fallbackWidthPx > 0 && fallbackHeightPx > 0 -> fallbackHeightPx >= fallbackWidthPx
        else -> true
    }

    /**
     * Resolves the authoritative live portrait state without being fooled by a stale pre-layout
     * `videoRootContainer` right after `onConfigurationChanged` fired.
     */
    fun resolveAuthoritativePortrait(
        configWidthDp: Int,
        configHeightDp: Int,
        configOrientation: Int,
        rootWidthPx: Int,
        rootHeightPx: Int,
        pendingConfigPortrait: Boolean? = null
    ): Boolean {
        if (pendingConfigPortrait != null) return pendingConfigPortrait
        val hasConfig = (configWidthDp > 0 && configHeightDp > 0) ||
            configOrientation == Configuration.ORIENTATION_PORTRAIT ||
            configOrientation == Configuration.ORIENTATION_LANDSCAPE
        val configPortrait = if (hasConfig) {
            resolveConfigPortrait(configWidthDp, configHeightDp, configOrientation)
        } else {
            null
        }
        val rootPortrait = if (rootWidthPx > 0 && rootHeightPx > 0) rootHeightPx >= rootWidthPx else null
        return configPortrait ?: rootPortrait ?: true
    }

    /**
     * Returns true ONLY when a container height change looks like soft-keyboard `adjustResize`
     * shrinkage — NEVER when the layout crosses the portrait <-> landscape orientation boundary.
     */
    fun isLikelyImeOnlyHeightChange(
        imeActive: Boolean,
        lastSentContainerW: Int,
        lastSentContainerH: Int,
        newW: Int,
        newH: Int
    ): Boolean {
        if (!imeActive || lastSentContainerW <= 0 || lastSentContainerH <= 0 || newW <= 0 || newH <= 0) {
            return false
        }
        val prevPortrait = lastSentContainerH >= lastSentContainerW
        val newPortrait = newH >= newW
        if (prevPortrait != newPortrait) {
            return false
        }
        val widthDelta = abs(newW - lastSentContainerW).toFloat() / lastSentContainerW.toFloat()
        return widthDelta <= 0.05f && newH != lastSentContainerH
    }

    /**
     * Resolves the most accurate live container pixel dimensions, protecting `SetOrientation` and
     * `Hello`/`HelloAck` from stale pre-layout `videoRootContainer` bounds when a configuration
     * rotation just arrived.
     *
     * Priority:
     * 1. Live `rootWidthPx x rootHeightPx` whenever valid AND consistent with [expectedPortrait].
     * 2. If `root` is stale (opposite orientation to [expectedPortrait]):
     *    a) `displayMetricsWidthPx x displayMetricsHeightPx` if valid and consistent with [expectedPortrait];
     *    b) `configWidthDp * density x configHeightDp * density` if valid and consistent;
     *    c) Transposed `rootHeightPx x rootWidthPx` so portrait/landscape dimensions are never inverted.
     * 3. When `root` has not laid out yet (`<= 0`), falls back to `displayMetrics` or `configDp * density`.
     */
    fun computeEffectiveContainerSize(
        rootWidthPx: Int,
        rootHeightPx: Int,
        displayMetricsWidthPx: Int,
        displayMetricsHeightPx: Int,
        configWidthDp: Int = 0,
        configHeightDp: Int = 0,
        density: Float = 0f,
        expectedPortrait: Boolean? = null
    ): Pair<Int, Int> {
        val rootValid = rootWidthPx > 0 && rootHeightPx > 0
        val rootMatchesExpected = rootValid && (
            expectedPortrait == null || (rootHeightPx >= rootWidthPx) == expectedPortrait
            )
        if (rootMatchesExpected) {
            return rootWidthPx to rootHeightPx
        }

        val metricsValid = displayMetricsWidthPx > 0 && displayMetricsHeightPx > 0
        if (metricsValid && (expectedPortrait == null || (displayMetricsHeightPx >= displayMetricsWidthPx) == expectedPortrait)) {
            return displayMetricsWidthPx to displayMetricsHeightPx
        }

        if (configWidthDp > 0 && configHeightDp > 0 && density.isFinite() && density > 0f) {
            val cfgW = (configWidthDp * density).roundToInt().coerceAtLeast(1)
            val cfgH = (configHeightDp * density).roundToInt().coerceAtLeast(1)
            if (expectedPortrait == null || (cfgH >= cfgW) == expectedPortrait) {
                return cfgW to cfgH
            }
            return cfgH to cfgW
        }

        if (rootValid) {
            return if (expectedPortrait != null && (rootHeightPx >= rootWidthPx) != expectedPortrait) {
                rootHeightPx to rootWidthPx
            } else {
                rootWidthPx to rootHeightPx
            }
        }

        if (metricsValid) {
            return if (expectedPortrait != null && (displayMetricsHeightPx >= displayMetricsWidthPx) != expectedPortrait) {
                displayMetricsHeightPx to displayMetricsWidthPx
            } else {
                displayMetricsWidthPx to displayMetricsHeightPx
            }
        }

        return 0 to 0
    }

    /**
     * Proportionally constrains [spec] to stay within hardware HEVC decoder limits when a tablet's
     * hardware decoder caps portrait height (e.g. `4096x2160` max height rejecting `1856x2960`
     * portrait frames). Tablets whose decoder already supports `spec` (e.g. Snapdragon 8 Gen 2
     * `8192x4320`) receive [spec] completely unchanged (1:1 native sharpness).
     */
    fun constrainVirtualDisplayForHardwareDecoder(
        spec: TargetDisplaySpec,
        limits: HardwareVideoSizeLimits,
        isSizeSupported: ((width: Int, height: Int) -> Boolean)? = null
    ): TargetDisplaySpec {
        if (spec.pixelWidth <= 0 || spec.pixelHeight <= 0) return spec
        val explicitlySupported = isSizeSupported?.invoke(spec.pixelWidth, spec.pixelHeight)
        if (explicitlySupported == true && (!limits.hasExplicitBounds ||
                (spec.pixelWidth <= limits.maxWidth && spec.pixelHeight <= limits.maxHeight))
        ) {
            return spec
        }
        if (!limits.hasExplicitBounds) {
            return spec
        }
        val withinBounds = spec.pixelWidth <= limits.maxWidth && spec.pixelHeight <= limits.maxHeight
        if (withinBounds && explicitlySupported != false) {
            return spec
        }

        val maxW = limits.maxWidth.coerceAtLeast(16)
        val maxH = limits.maxHeight.coerceAtLeast(16)
        val scaleDown = min(
            1.0,
            min(maxW.toDouble() / spec.pixelWidth.toDouble(), maxH.toDouble() / spec.pixelHeight.toDouble())
        )
        var targetW = alignDown16((spec.pixelWidth * scaleDown), maxW)
        var targetH = alignDown16((spec.pixelHeight * scaleDown), maxH)

        // If `isSizeSupported` still rejects the scaled size (e.g. macroblock-rate or codec-specific
        // quirk), step down proportionally in 10% increments up to 4 times while preserving orientation.
        if (isSizeSupported != null && !isSizeSupported(targetW, targetH)) {
            var factor = 0.90
            repeat(4) {
                val candW = alignDown16(targetW * factor, maxW)
                val candH = alignDown16(targetH * factor, maxH)
                if (candW >= 320 && candH >= 320 && isSizeSupported(candW, candH)) {
                    targetW = candW
                    targetH = candH
                    return@repeat
                }
                factor -= 0.10
            }
        }

        // Preserve portrait/landscape invariant even after 16px rounding.
        if (spec.isPortrait && targetH < targetW && targetW <= maxH && targetH <= maxW) {
            val tmp = targetW
            targetW = targetH
            targetH = tmp
        } else if (!spec.isPortrait && targetW < targetH && targetH <= maxW && targetW <= maxH) {
            val tmp = targetW
            targetW = targetH
            targetH = tmp
        }

        return spec.copy(
            pixelWidth = targetW,
            pixelHeight = targetH
        )
    }

    private fun alignDown16(value: Double, maxBound: Int): Int {
        val floored = (value.toInt() / 16) * 16
        val maxAligned = (maxBound / 16) * 16
        return floored.coerceIn(16, maxAligned.coerceAtLeast(16))
    }

    /**
     * Probes the maximum hardware HEVC decoder dimensions from Android `MediaCodecList` once at
     * session startup. Returns unconstrained `(0, 0)` on JVM tests or if codec query fails.
     */
    fun probeHardwareHevcDecoderLimits(): HardwareVideoSizeLimits {
        return try {
            val codecs = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            var bestMaxW = 0
            var bestMaxH = 0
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
                val videoCaps = try {
                    info.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_HEVC)?.videoCapabilities
                } catch (_: Throwable) {
                    null
                } ?: continue
                val wUpper = videoCaps.supportedWidths?.upper ?: 0
                val hUpper = videoCaps.supportedHeights?.upper ?: 0
                if (wUpper > bestMaxW) bestMaxW = wUpper
                if (hUpper > bestMaxH) bestMaxH = hUpper
            }
            HardwareVideoSizeLimits(maxWidth = bestMaxW, maxHeight = bestMaxH)
        } catch (_: Throwable) {
            HardwareVideoSizeLimits()
        }
    }
}

/**
 * Pure JVM-testable coordinator reconciling asynchronous `onConfigurationChanged` and
 * `OnLayoutChangeListener` callbacks during Android tablet/phone rotations.
 *
 * Solves three real-device rotation bugs:
 * 1. `onConfigurationChanged` fires BEFORE `videoRootContainer` re-lays out, so `root.width/height`
 *    still holds the old landscape size; this coordinator keeps [pendingConfigPortrait] armed so
 *    deferred reconciliation is scheduled instead of dropped.
 * 2. Intermediate stale `OnLayoutChangeListener` passes (e.g. closing the More bottom sheet) still
 *    report old landscape bounds right after `onConfigurationChanged(portrait)`; this coordinator
 *    flags them [ContainerLayoutDisposition.STALE_PRE_LAYOUT] so UI state never flips backward.
 * 3. Deduplicates orientation confirmation toasts between `OrientationChangeVerifier` and the
 *    subsequent `SetOrientation` dispatch.
 */
class OrientationLayoutReconciler {
    @Volatile
    var pendingConfigPortrait: Boolean? = null
        private set

    private var pendingConfigWidthDp: Int = 0
    private var pendingConfigHeightDp: Int = 0
    private var pendingConfigDensity: Float = 0f

    private var lastConfirmedToastPortrait: Boolean? = null
    private var lastConfirmedToastAtMs: Long = Long.MIN_VALUE

    @Synchronized
    fun onConfigurationChanged(
        portraitNow: Boolean,
        configWidthDp: Int,
        configHeightDp: Int,
        density: Float,
        currentRootWidthPx: Int,
        currentRootHeightPx: Int
    ): Boolean {
        val rootAlreadyMatches = currentRootWidthPx > 0 && currentRootHeightPx > 0 &&
            (currentRootHeightPx >= currentRootWidthPx) == portraitNow
        if (rootAlreadyMatches) {
            pendingConfigPortrait = null
            pendingConfigWidthDp = 0
            pendingConfigHeightDp = 0
            pendingConfigDensity = 0f
            return false
        }
        pendingConfigPortrait = portraitNow
        pendingConfigWidthDp = configWidthDp
        pendingConfigHeightDp = configHeightDp
        pendingConfigDensity = density
        return true
    }

    @Synchronized
    fun onContainerLayout(newWidthPx: Int, newHeightPx: Int): ContainerLayoutDisposition {
        if (newWidthPx <= 0 || newHeightPx <= 0) {
            return ContainerLayoutDisposition.STALE_PRE_LAYOUT
        }
        val pending = pendingConfigPortrait
        val layoutPortrait = newHeightPx >= newWidthPx
        if (pending != null && layoutPortrait != pending) {
            return ContainerLayoutDisposition.STALE_PRE_LAYOUT
        }
        pendingConfigPortrait = null
        pendingConfigWidthDp = 0
        pendingConfigHeightDp = 0
        pendingConfigDensity = 0f
        return ContainerLayoutDisposition.SETTLED
    }

    @Synchronized
    fun resolveTargetContainerSize(
        rootWidthPx: Int,
        rootHeightPx: Int,
        displayMetricsWidthPx: Int,
        displayMetricsHeightPx: Int,
        density: Float
    ): Pair<Int, Int> {
        val effectiveDensity = if (pendingConfigDensity > 0f) pendingConfigDensity else density
        return SessionOrientationGeometry.computeEffectiveContainerSize(
            rootWidthPx = rootWidthPx,
            rootHeightPx = rootHeightPx,
            displayMetricsWidthPx = displayMetricsWidthPx,
            displayMetricsHeightPx = displayMetricsHeightPx,
            configWidthDp = pendingConfigWidthDp,
            configHeightDp = pendingConfigHeightDp,
            density = effectiveDensity,
            expectedPortrait = pendingConfigPortrait
        )
    }

    @Synchronized
    fun shouldTriggerGeometrySync(
        lastSentContainerW: Int,
        lastSentContainerH: Int,
        lastSentPortrait: Boolean,
        candidateW: Int,
        candidateH: Int
    ): GeometrySyncTrigger {
        if (candidateW <= 0 || candidateH <= 0) return GeometrySyncTrigger.NONE
        val candidatePortrait = pendingConfigPortrait ?: (candidateH >= candidateW)
        if (candidatePortrait != lastSentPortrait) {
            return GeometrySyncTrigger.ORIENTATION_FLIP
        }
        if (lastSentContainerW <= 0 || lastSentContainerH <= 0) {
            return GeometrySyncTrigger.GEOMETRY_RESIZE
        }
        return if (VelaDisplayProfile.hasMeaningfulGeometryChange(
                lastSentContainerW,
                lastSentContainerH,
                candidateW,
                candidateH
            )
        ) {
            GeometrySyncTrigger.GEOMETRY_RESIZE
        } else {
            GeometrySyncTrigger.NONE
        }
    }

    @Synchronized
    fun recordConfirmedOrientationToast(isPortrait: Boolean, nowMs: Long) {
        lastConfirmedToastPortrait = isPortrait
        lastConfirmedToastAtMs = nowMs
    }

    @Synchronized
    fun shouldSuppressDuplicateOrientationToast(
        isPortrait: Boolean,
        nowMs: Long,
        windowMs: Long = DUPLICATE_TOAST_SUPPRESS_WINDOW_MS
    ): Boolean {
        val prevPortrait = lastConfirmedToastPortrait ?: return false
        val lastAt = lastConfirmedToastAtMs
        if (lastAt == Long.MIN_VALUE) return false
        return prevPortrait == isPortrait && (nowMs - lastAt) in 0L..windowMs
    }

    @Synchronized
    fun clearPending() {
        pendingConfigPortrait = null
        pendingConfigWidthDp = 0
        pendingConfigHeightDp = 0
        pendingConfigDensity = 0f
    }

    companion object {
        const val DUPLICATE_TOAST_SUPPRESS_WINDOW_MS: Long = 1_500L
        /**
         * Settling debounce (`400ms`) used during initial connection handshake / rapid handheld
         * sensor wobble so transient Portrait <-> Landscape flips do not trigger back-to-back
         * host virtual-display & MFT encoder teardowns.
         */
        const val INITIAL_CONNECT_ORIENTATION_DEBOUNCE_MS: Long = 400L
        /**
         * Initial post-connect settling window (`1500ms`) during which rapid handheld
         * Portrait <-> Landscape flips use [INITIAL_CONNECT_ORIENTATION_DEBOUNCE_MS] so host
         * virtual displays and MFT encoders do not rebuild repeatedly right after connect.
         */
        const val INITIAL_CONNECT_ORIENTATION_SETTLE_WINDOW_MS: Long = 1_500L

        fun isInitialConnectSettling(connectedAtMs: Long, nowMs: Long): Boolean =
            connectedAtMs > 0L &&
                nowMs >= connectedAtMs &&
                (nowMs - connectedAtMs) < INITIAL_CONNECT_ORIENTATION_SETTLE_WINDOW_MS

        /**
         * Host virtual-display geometry (`SetOrientation`) must ONLY be synchronized while
         * `SessionActivity` is in the foreground AND holds window focus.
         *
         * Switching out of a landscape fullscreen game to a portrait launcher/chat app dispatches
         * `onConfigurationChanged(PORTRAIT)` while the activity is paused or unfocused; forwarding
         * that transient background flip resizes the Windows virtual monitor (`2600x1200 ->
         * 1200x2600 -> 2600x1200`) underneath the fullscreen game and permanently displaces its
         * window/swapchain rect.
         */
        fun canSyncHostGeometry(isForeground: Boolean, hasWindowFocus: Boolean): Boolean =
            isForeground && hasWindowFocus

        /**
         * Uses the full resize debounce window (`>= 250ms`) on the first geometry check after
         * returning from background/unfocused state so brief OEM app-switch rotation animations
         * settle back to landscape before deciding whether a host `SetOrientation` is needed.
         * During initial connect settling (`initialConnectSettling == true`), applies at least
         * [INITIAL_CONNECT_ORIENTATION_DEBOUNCE_MS] (`400ms`) to coalesce rapid sensor wobble.
         */
        fun resolveGeometrySyncDebounceMs(
            trigger: GeometrySyncTrigger,
            orientationDebounceMs: Long,
            resizeDebounceMs: Long,
            resumeSettleActive: Boolean,
            initialConnectSettling: Boolean = false
        ): Long = when {
            initialConnectSettling -> maxOf(
                INITIAL_CONNECT_ORIENTATION_DEBOUNCE_MS,
                orientationDebounceMs,
                resizeDebounceMs
            )
            resumeSettleActive -> maxOf(orientationDebounceMs, resizeDebounceMs)
            trigger == GeometrySyncTrigger.ORIENTATION_FLIP -> orientationDebounceMs
            else -> resizeDebounceMs
        }
    }
}

/**
 * Pure JVM-testable guard closing the `surfaceDestroyed -> surfaceCreated -> surfaceChanged`
 * NDK/Kotlin video decode race during Android tablet rotation.
 */
object NdkSurfaceFallbackGuard {
    /**
     * Decides whether an incoming Kotlin `onSlotVideoFrame` callback should tear down the active
     * NDK decoder and switch to Kotlin `MediaCodec`.
     *
     * When `ndkActive == true` and live 7-element NDK telemetry reports `fallbackTriggered == 0L`,
     * the current NDK decoder is healthy and this frame escaped from Tokio during the brief
     * `surfaceDestroyed -> surfaceCreated` rotation window; dropping it avoids tearing down the
     * freshly attached NDK decoder and causing a Kotlin<->NDK ping-pong freeze.
     */
    fun shouldAcceptFallbackFromVideoFrame(
        ndkActive: Boolean,
        ndkTelemetry: LongArray?
    ): Boolean {
        if (!ndkActive) return true
        if (ndkTelemetry != null && ndkTelemetry.size >= 7 && ndkTelemetry[6] == 0L) {
            return false
        }
        return true
    }

    /**
     * Decides whether `SurfaceHolder.Callback.surfaceChanged` should attempt to attach/re-attach
     * NDK `AMediaCodec` on the same `Surface` instance.
     */
    fun shouldAttemptNdkAttachOnSurfaceChanged(
        ndkActive: Boolean,
        sameSurface: Boolean,
        ndkFallbackLatchedForConnection: Boolean
    ): Boolean {
        if (sameSurface && ndkActive) return false
        if (sameSurface && !ndkActive && ndkFallbackLatchedForConnection) return false
        return true
    }
}

/**
 * Final viewport resolution & scale committed atomically when a rotation transition completes.
 */
data class RotationCommitResult(
    val width: Int,
    val height: Int,
    val scale: Int?
)

/**
 * Pure JVM-testable coordinator guaranteeing one-shot smooth Android rotation transitions:
 * - Holds the pre-rotation snapshot cover while `onConfigurationChanged` + layout + host virtual
 *   display reconfiguration settle.
 * - Defers `DisplayChanged` size commits for virtual displays until the first matching-orientation
 *   frame actually renders (eliminating intermediate stretching / multi-bounce aspect flashes).
 * - Immediately completes physical/locked-orientation rotations as soon as container layout settles.
 * - Bounds every transition with a safety timeout so the UI always converges cleanly.
 */
class RotationTransitionCoordinator {
    private var nextToken: Long = 0L

    @Volatile
    var active: Boolean = false
        private set

    var token: Long = 0L
        private set

    var targetPortrait: Boolean = true
        private set

    var expectHostOrientationChange: Boolean = false
        private set

    var armedAtMs: Long = 0L
        private set

    var layoutSettled: Boolean = false
        private set

    var hostFrameSettled: Boolean = false
        private set

    private var pendingHostVideoSize: Pair<Int, Int>? = null
    private var pendingHostVideoScale: Int? = null

    @Synchronized
    fun arm(
        targetPortrait: Boolean,
        expectHostOrientationChange: Boolean,
        layoutAlreadySettled: Boolean,
        nowMs: Long
    ): Long {
        val t = ++nextToken
        this.token = t
        this.active = true
        this.targetPortrait = targetPortrait
        this.expectHostOrientationChange = expectHostOrientationChange
        this.armedAtMs = nowMs
        this.layoutSettled = layoutAlreadySettled
        this.hostFrameSettled = !expectHostOrientationChange
        this.pendingHostVideoSize = null
        this.pendingHostVideoScale = null
        return t
    }

    /**
     * Records a settled container layout. Returns `true` when the rotation is fully ready to
     * commit immediately (e.g. physical display or orientation-locked session).
     */
    @Synchronized
    fun onContainerLayoutSettled(widthPx: Int, heightPx: Int): Boolean {
        if (!active || widthPx <= 0 || heightPx <= 0) return false
        if ((heightPx >= widthPx) == targetPortrait) {
            layoutSettled = true
        }
        return layoutSettled && hostFrameSettled
    }

    /**
     * Defers host `DisplayChanged` resolution updates during an active virtual-display rotation so
     * the outgoing `SurfaceView` is never stretched before a matching-orientation frame arrives.
     * Returns `true` when the caller must defer resizing.
     */
    @Synchronized
    fun onDisplayChanged(width: Int, height: Int, scale: Int): Boolean {
        if (!active || !expectHostOrientationChange) return false
        if (width > 0 && height > 0) {
            pendingHostVideoSize = width to height
        }
        pendingHostVideoScale = scale.coerceIn(1, 4)
        return true
    }

    /**
     * Evaluates a newly rendered video frame against the active rotation target.
     * Returns non-null [RotationCommitResult] only when the transition can commit atomically.
     */
    @Synchronized
    fun onRenderedFrame(frameWidth: Int, frameHeight: Int): RotationCommitResult? {
        if (!active) return null
        if (expectHostOrientationChange) {
            val matchesOrientation = frameWidth > 0 && frameHeight > 0 &&
                (frameHeight >= frameWidth) == targetPortrait
            if (!matchesOrientation) return null
            hostFrameSettled = true
        }
        if (layoutSettled && hostFrameSettled) {
            return consumeLocked(overrideWidth = frameWidth, overrideHeight = frameHeight)
        }
        return null
    }

    /**
     * Consumes the active transition if [expectedToken] matches, returning any deferred host video
     * dimensions so layout always converges even if a host frame was delayed or dropped.
     */
    @Synchronized
    fun onTimeout(expectedToken: Long): RotationCommitResult? {
        if (!active || token != expectedToken) return null
        return consumeLocked(overrideWidth = 0, overrideHeight = 0)
    }

    /**
     * Consumes a ready transition (typically called after [onContainerLayoutSettled] returns `true`
     * for physical/locked displays).
     */
    @Synchronized
    fun consumeIfReady(): RotationCommitResult? {
        if (!active || !layoutSettled || !hostFrameSettled) return null
        return consumeLocked(overrideWidth = 0, overrideHeight = 0)
    }

    @Synchronized
    fun clear() {
        active = false
        layoutSettled = false
        hostFrameSettled = false
        pendingHostVideoSize = null
        pendingHostVideoScale = null
    }

    private fun consumeLocked(overrideWidth: Int, overrideHeight: Int): RotationCommitResult {
        val pendingSize = pendingHostVideoSize
        val pendingScale = pendingHostVideoScale
        val finalW = if (overrideWidth > 0) overrideWidth else pendingSize?.first ?: 0
        val finalH = if (overrideHeight > 0) overrideHeight else pendingSize?.second ?: 0
        active = false
        layoutSettled = false
        hostFrameSettled = false
        pendingHostVideoSize = null
        pendingHostVideoScale = null
        return RotationCommitResult(width = finalW, height = finalH, scale = pendingScale)
    }

    companion object {
        const val DEFAULT_TIMEOUT_MS: Long = 2_400L
        const val HINT_PILL_DELAY_MS: Long = 450L
    }
}
