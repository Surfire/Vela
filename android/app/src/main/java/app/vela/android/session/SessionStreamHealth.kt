package app.vela.android.session

/**
 * Honest classification of live remote video stream health.
 *
 * Invariant: [STATIC_IDLE] is NEVER guessed from low FPS (`0..9 fps`). It is emitted strictly
 * when an explicit lossless still / static-idle signal (`stillActive || staticIdleSignal`) is true.
 */
enum class StreamHealthKind {
    DISCONNECTED,
    CONNECTING,
    MEASURING,
    STATIC_IDLE,
    STALLED,
    LOW_FPS,
    HEALTHY
}

data class StreamHealthStatus(
    val kind: StreamHealthKind,
    val actualFps: Int,
    val targetRefreshHz: Int,
    val hudFpsLabel: String,
    val moreStatusLine: String,
    val needsRecoveryAction: Boolean,
    val recoveryHint: String? = null
)

/**
 * Pure JVM-testable classifier separating:
 * - User target refresh rate ([targetRefreshHz], e.g. 60 / 120 Hz)
 * - Actual live decoded FPS ([actualFps])
 * - Genuine static/idle/still signal ([stillActive] / [staticIdleSignal])
 *
 * Whenever FPS drops to `0..9 fps` WITHOUT an explicit static/idle signal (stalled, congested,
 * or thermally throttled), surfaces an honest low-FPS / recovering status with
 * `needsRecoveryAction = true` so the user can immediately request a keyframe or reconnect.
 */
object SessionStreamHealthClassifier {
    const val LOW_FPS_THRESHOLD = 10
    const val HEARTBEAT_FRESH_WINDOW_MS = 8_000L
    const val STATIC_IDLE_INPUT_QUIET_MS = 1_500L

    /**
     * Computes a truthful static-idle signal for event-driven dirty-frame desktops without
     * guessing from low FPS alone.
     *
     * Returns `true` strictly when:
     * - The session is connected, has rendered its first frame, is not recovering, and is not
     *   thermally throttled.
     * - Decoded FPS is below [LOW_FPS_THRESHOLD].
     * - A valid heartbeat `Pong` (`rttMs > 0f`) was received within [heartbeatFreshWindowMs].
     * - No remote user input (touch/mouse/keyboard/scroll/stylus/text) occurred within
     *   [inputQuietMs].
     */
    fun computeStaticIdleSignal(
        isConnected: Boolean,
        hasFirstFrame: Boolean,
        waitingForFrameRecovery: Boolean,
        thermalThrottled: Boolean,
        actualFps: Int,
        rttMs: Float,
        lastPongAtMs: Long,
        lastRemoteInputAtMs: Long,
        nowMs: Long,
        heartbeatFreshWindowMs: Long = HEARTBEAT_FRESH_WINDOW_MS,
        inputQuietMs: Long = STATIC_IDLE_INPUT_QUIET_MS
    ): Boolean {
        if (!isConnected || !hasFirstFrame || waitingForFrameRecovery || thermalThrottled) {
            return false
        }
        val safeFps = actualFps.coerceAtLeast(0)
        if (safeFps >= LOW_FPS_THRESHOLD) {
            return false
        }
        val recentHeartbeatHealthy = rttMs.isFinite() &&
            rttMs > 0f &&
            lastPongAtMs > 0L &&
            nowMs >= lastPongAtMs &&
            (nowMs - lastPongAtMs) <= heartbeatFreshWindowMs
        if (!recentHeartbeatHealthy) {
            return false
        }
        return lastRemoteInputAtMs <= 0L ||
            (nowMs >= lastRemoteInputAtMs && (nowMs - lastRemoteInputAtMs) >= inputQuietMs)
    }

    fun classify(
        isConnected: Boolean,
        hasFirstFrame: Boolean,
        waitingForFrameRecovery: Boolean,
        actualFps: Int,
        targetRefreshHz: Int,
        stillActive: Boolean,
        staticIdleSignal: Boolean = false,
        thermalThrottled: Boolean = false,
        hasReceivedFpsSample: Boolean = true,
        disconnectedStatusText: String = "未连接"
    ): StreamHealthStatus {
        val safeFps = actualFps.coerceAtLeast(0)
        val safeTargetHz = targetRefreshHz.coerceIn(30, 240)

        if (!isConnected) {
            return StreamHealthStatus(
                kind = StreamHealthKind.DISCONNECTED,
                actualFps = 0,
                targetRefreshHz = safeTargetHz,
                hudFpsLabel = "--/${safeTargetHz}Hz",
                moreStatusLine = disconnectedStatusText.ifBlank { "未连接" },
                needsRecoveryAction = false
            )
        }

        if (waitingForFrameRecovery) {
            return StreamHealthStatus(
                kind = StreamHealthKind.STALLED,
                actualFps = safeFps,
                targetRefreshHz = safeTargetHz,
                hudFpsLabel = "${safeFps}/${safeTargetHz}Hz · 画面恢复中",
                moreStatusLine = "已连接 · 画面等待恢复 (${safeFps}fps / 目标 ${safeTargetHz}Hz)",
                needsRecoveryAction = true,
                recoveryHint = "请求关键帧或重连以恢复画面"
            )
        }

        if (!hasFirstFrame) {
            return StreamHealthStatus(
                kind = StreamHealthKind.CONNECTING,
                actualFps = 0,
                targetRefreshHz = safeTargetHz,
                hudFpsLabel = "首帧中 · 目标${safeTargetHz}Hz",
                moreStatusLine = "已连接 · 等待首帧 (目标 ${safeTargetHz}Hz)",
                needsRecoveryAction = false
            )
        }

        // Static / power-saving mode ONLY when an explicit still/static-idle signal is active.
        if (stillActive || staticIdleSignal) {
            val suffix = if (stillActive) "4:4:4" else "静止"
            return StreamHealthStatus(
                kind = StreamHealthKind.STATIC_IDLE,
                actualFps = safeFps,
                targetRefreshHz = safeTargetHz,
                hudFpsLabel = "静止省电 · $suffix (目标${safeTargetHz}Hz)",
                moreStatusLine = "已连接 · 静止省电 ($suffix)",
                needsRecoveryAction = false
            )
        }

        if (!hasReceivedFpsSample && safeFps == 0) {
            return StreamHealthStatus(
                kind = StreamHealthKind.MEASURING,
                actualFps = 0,
                targetRefreshHz = safeTargetHz,
                hudFpsLabel = "采样中 · 目标${safeTargetHz}Hz",
                moreStatusLine = "已连接 · 目标 ${safeTargetHz}Hz",
                needsRecoveryAction = false
            )
        }

        if (safeFps == 0) {
            return StreamHealthStatus(
                kind = StreamHealthKind.STALLED,
                actualFps = 0,
                targetRefreshHz = safeTargetHz,
                hudFpsLabel = "0/${safeTargetHz}Hz · 画面停滞",
                moreStatusLine = "已连接 · 0fps 停滞恢复中 (目标 ${safeTargetHz}Hz)",
                needsRecoveryAction = true,
                recoveryHint = "画面未更新，可刷新关键帧或重新连接"
            )
        }

        if (safeFps < LOW_FPS_THRESHOLD) {
            val hudReason = if (thermalThrottled) "温控低帧" else "低帧恢复中"
            val moreReason = if (thermalThrottled) "温控降帧" else "低帧波动"
            return StreamHealthStatus(
                kind = StreamHealthKind.LOW_FPS,
                actualFps = safeFps,
                targetRefreshHz = safeTargetHz,
                hudFpsLabel = "${safeFps}/${safeTargetHz}Hz · $hudReason",
                moreStatusLine = "已连接 · ${safeFps}fps $moreReason (目标 ${safeTargetHz}Hz)",
                needsRecoveryAction = true,
                recoveryHint = if (thermalThrottled) {
                    "设备触发温控降帧，可降低刷新率或刷新关键帧"
                } else {
                    "当前帧率偏低，可尝试请求关键帧或重连"
                }
            )
        }

        return StreamHealthStatus(
            kind = StreamHealthKind.HEALTHY,
            actualFps = safeFps,
            targetRefreshHz = safeTargetHz,
            hudFpsLabel = "${safeFps}/${safeTargetHz}Hz",
            moreStatusLine = "已连接 · ${safeFps}fps (目标 ${safeTargetHz}Hz)",
            needsRecoveryAction = false
        )
    }
}
